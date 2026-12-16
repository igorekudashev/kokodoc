//! The application window: tabs, toolbar, keyboard shortcuts, and everything between the interface and the
//! documents.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, Context, FontId, Frame, Key, KeyboardShortcut, Layout, Margin, Modifiers, Pos2, Rect,
    RichText, TextEdit, Ui, ViewportId, vec2,
};
use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::docx::{Input as WordInput, Pick, is_docx};
use kokodoc_engine::images::PictureSource;
use kokodoc_engine::pages::{PageId, PageKey};
use kokodoc_engine::pdf::Point;
use kokodoc_engine::render::Renderer;
use kokodoc_engine::safety::{Mutex, guarded};
use kokodoc_engine::session::{Notice, Phase, Session, Status};
use kokodoc_engine::vsdx::{Change, Kind, is_vsdx};

use crate::commands::UiCommand;
use crate::crash;
use crate::files::{self, Dialogs, Purpose};
use crate::messages;
use crate::printing::{Pages, PrintWindow};
use crate::questions::{Answer, Question};
use crate::selection;
use crate::settings::Settings;
use crate::sidebar::{self, Panel, PanelView};
use crate::tab::{Tab, select_all_text};
use crate::theme::{self, icon};
use crate::tiles::TileCache;
use crate::view::{ViewAction, ZoomMode};

const ZOOM_IN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus);
const ZOOM_IN_EQUALS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Equals);
const ZOOM_OUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Minus);
const ZOOM_RESET: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num0);
const SELECT_ALL: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::A);

/// Keys that work everywhere. Combinations with Shift come first: the others would match them as well.
const SHORTCUTS: &[(Modifiers, Key, UiCommand)] = &[
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::S, UiCommand::SaveAs),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Z, UiCommand::Redo),
    (Modifiers::COMMAND, Key::T, UiCommand::NewTab),
    (Modifiers::COMMAND, Key::O, UiCommand::Open),
    (Modifiers::COMMAND, Key::S, UiCommand::Save),
    (Modifiers::COMMAND, Key::P, UiCommand::Print),
    (Modifiers::COMMAND, Key::Z, UiCommand::Undo),
    (Modifiers::COMMAND, Key::Y, UiCommand::Redo),
    (Modifiers::COMMAND, Key::F, UiCommand::Find),
    (Modifiers::COMMAND, Key::W, UiCommand::CloseTab),
    (Modifiers::COMMAND, Key::E, UiCommand::Edit),
];

/// Message in the corner that disappears by itself.
struct Toast {
    text: String,
    error: bool,
    until: f64,
}

mod windows;
use windows::{Drag, Strip};

/// Child viewports run independently on the UI thread. Their callbacks keep a weak reference only.
pub struct App {
    desktop: Arc<Mutex<Desktop>>,
    incoming: Option<std::sync::mpsc::Receiver<Vec<PathBuf>>>,
}

struct Desktop {
    ctx: Context,
    renderer: Renderer,
    cache: TileCache,
    settings: Settings,
    /// The window being drawn. Between callbacks this is always the root.
    window: Window,
    others: Vec<Window>,
    next_window: u64,
    drag: Option<Drag>,
    /// What is printed goes to this file (automatic tests).
    print_output: Option<PathBuf>,
}

/// A start tab has no document thread. A document carries its repaint address when changing windows.
struct Slot {
    document: Option<Box<Tab>>,
    repaint: Arc<Mutex<ViewportId>>,
}

impl Slot {
    fn new(id: ViewportId) -> Self {
        Self { document: None, repaint: Arc::new(Mutex::new(id)) }
    }

    fn wake(&self, ctx: &Context) -> Arc<dyn Fn() + Send + Sync> {
        let (address, ctx) = (self.repaint.clone(), ctx.clone());
        Arc::new(move || {
            let id = *address.lock();
            ctx.request_repaint_of(id);
        })
    }
}

struct Window {
    id: ViewportId,
    builder: egui::ViewportBuilder,
    strip: Strip,
    theme: Option<egui::SystemTheme>,
    wake: Arc<dyn Fn() + Send + Sync>,
    tabs: Vec<Slot>,
    active: usize,
    toasts: Vec<Toast>,
    focus_search: bool,
    question: Option<Question>,
    printing: PrintWindow,
    /// The window is being closed; documents with unsaved changes are dealt with one after the other.
    quitting: bool,
    /// Text collected in the background for the clipboard.
    clipboard: Arc<Mutex<Option<String>>>,
    dialogs: Dialogs,
    pages_area: Rect,
    busy_since: Option<f64>,
    window_title: String,
    paste_at: Option<(u64, PageId, Point, f64)>,
    failed_frames: u32,
}

impl Window {
    fn new(ctx: &Context, id: ViewportId, builder: egui::ViewportBuilder) -> Self {
        let repaint = ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || repaint.request_repaint_of(id));
        Self {
            id,
            builder,
            strip: Strip::default(),
            theme: None,
            dialogs: Dialogs::new(wake.clone()),
            printing: PrintWindow::new(wake.clone()),
            wake,
            tabs: vec![Slot::new(id)],
            active: 0,
            toasts: Vec::new(),
            focus_search: false,
            question: None,
            quitting: false,
            clipboard: Arc::default(),
            pages_area: Rect::NOTHING,
            busy_since: None,
            window_title: String::new(),
            paste_at: None,
            failed_frames: 0,
        }
    }

    fn document(&self) -> Option<&Tab> {
        self.tabs.get(self.active)?.document.as_deref()
    }

    fn document_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)?.document.as_deref_mut()
    }

    fn documents(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().filter_map(|s| s.document.as_deref())
    }

    fn documents_mut(&mut self) -> impl Iterator<Item = &mut Tab> {
        self.tabs.iter_mut().filter_map(|s| s.document.as_deref_mut())
    }

    fn find(&self, mut test: impl FnMut(&Tab) -> bool) -> Option<usize> {
        self.tabs.iter().position(|slot| slot.document.as_deref().is_some_and(&mut test))
    }

    fn take(&mut self, index: usize) -> Slot {
        let slot = self.tabs.remove(index);
        if self.active > index || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        slot
    }

    fn insert(&mut self, index: usize, slot: Slot) {
        *slot.repaint.lock() = self.id;
        self.tabs.insert(index, slot);
        self.active = index;
    }

    fn blocked(&self) -> bool {
        self.quitting || self.question.is_some() || self.printing.is_open() || self.dialogs.pending()
    }
}

const MAX_FAILED_FRAMES: u32 = 5;

impl App {
    pub fn new(ctx: &Context, files: Vec<PathBuf>, settings: Settings) -> Self {
        theme::install(ctx);
        if let Some(dark) = settings.dark {
            ctx.set_theme(egui::Theme::from_dark_mode(dark));
        }
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let mut desktop = Desktop {
            ctx: ctx.clone(),
            renderer: Renderer::for_windows(),
            cache: TileCache::default(),
            window: Window::new(ctx, ViewportId::ROOT, Default::default()),
            others: Vec::new(),
            next_window: 1,
            settings,
            drag: None,
            print_output: None,
        };
        for file in files {
            desktop.open(&file);
        }
        Self { desktop: Arc::new(Mutex::new(desktop)), incoming: None }
    }

    pub fn receive_windows(&mut self, requests: std::sync::mpsc::Receiver<Vec<PathBuf>>) {
        self.incoming = Some(requests);
    }

    pub fn open(&mut self, path: &Path) {
        self.desktop.lock().open(path);
    }

    // ---- for automatic tests ----

    pub fn go_to_page(&mut self, page: usize) {
        if let Some(tab) = self.desktop.lock().window.document_mut() {
            tab.view.go_to(page - 1, 0.0);
        }
    }

    pub fn hit_count(&self) -> usize {
        self.desktop.lock().window.document().and_then(|t| t.finder.search.as_ref()).map_or(0, |s| s.hit_count())
    }

    pub fn status(&self) -> Option<Status> {
        self.desktop.lock().window.document().map(|t| t.session.status())
    }

    pub fn prepare_answer(&mut self, files: Vec<PathBuf>) {
        self.desktop.lock().window.dialogs.prepare_answer(files);
    }

    pub fn prepare_print_output(&mut self, file: PathBuf) {
        self.desktop.lock().print_output = Some(file);
    }

    pub fn is_settled(&self) -> bool {
        let desktop = self.desktop.lock();
        desktop.renderer.is_idle()
            && desktop.windows().flat_map(Window::documents).all(|t| {
                let status = t.session.status();
                let searching = t.finder.search.as_ref().is_some_and(|s| !s.is_finished());
                !searching
                    && !t.session.diagram_pending()
                    && !t.session.docx_pending()
                    && status.phase != Phase::Opening
                    && status.busy.is_none()
                    && status.printing.is_none()
            })
    }
}

impl Desktop {
    fn windows(&self) -> impl Iterator<Item = &Window> {
        std::iter::once(&self.window).chain(&self.others)
    }

    fn open(&mut self, path: &Path) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        // Keep a single editing session for each file, even across windows.
        if let Some((id, index)) = self.tab_with(&path) {
            if self.window.document().is_none() && self.window.tabs.len() > 1 {
                self.window.take(self.window.active);
            }
            if id == self.window.id {
                self.window.active =
                    self.window.find(|t| t.session.status().path.as_deref() == Some(&path)).unwrap_or(index);
            } else if let Some(other) = self.others.iter_mut().find(|w| w.id == id) {
                other.active = index;
                self.ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Minimized(false));
                self.ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
            }
            return;
        }
        self.settings.remember(&path);
        let mut slot = Slot::new(self.window.id);
        let session = Session::open(&path, &self.renderer, slot.wake(&self.ctx));
        slot.document = Some(Box::new(Tab::new(session, self.settings.panel)));
        self.add_tab(slot);
    }

    fn join(&mut self, files: Vec<PathBuf>) {
        let mut slot = Slot::new(self.window.id);
        let mut tab = Tab::new(
            Session::create(files.clone(), &self.renderer, slot.wake(&self.ctx)),
            self.settings.panel.or(Some(Panel::Pages)),
        );
        if let [file] = &files[..] {
            tab.suggested_name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        }
        slot.document = Some(Box::new(tab));
        self.add_tab(slot);
    }

    /// Opening a file on a start page replaces just that page.
    fn add_tab(&mut self, slot: Slot) {
        let window = &mut self.window;
        if window.document().is_none() && !window.tabs.is_empty() {
            window.tabs[window.active] = slot;
        } else {
            window.insert(window.tabs.len(), slot);
        }
    }

    fn tab_with(&self, path: &Path) -> Option<(ViewportId, usize)> {
        self.windows().find_map(|w| {
            let at = w.find(|t| t.session.status().path.as_deref() == Some(path))?;
            Some((w.id, at))
        })
    }

    fn tab(&mut self, id: u64) -> Option<&mut Tab> {
        self.window.documents_mut().find(|t| t.session.id() == id)
    }

    fn toast(&mut self, ctx: &Context, text: impl Into<String>, error: bool) {
        let (text, until) = (text.into(), now(ctx) + if error { 8.0 } else { 4.0 });
        self.window.toasts.retain(|t| t.text != text);
        self.window.toasts.push(Toast { text, error, until });
    }

    /// Closes a document, after a question if there are unsaved changes.
    fn close_tab(&mut self, index: usize) {
        let Some(tab) = self.window.tabs[index].document.as_deref_mut() else {
            return self.remove_tab(index);
        };
        let typed = tab.has_typed();
        tab.finish_typing();
        let status = tab.session.status();
        if status.phase == Phase::Ready && (status.modified || typed || status.busy.is_some()) {
            self.window.active = index;
            if status.busy.is_none() {
                self.window.question = Some(Question::Close { tab: tab.session.id(), name: tab.name(&status) });
            }
            return;
        }
        self.remove_tab(index);
    }

    fn remove_tab(&mut self, index: usize) {
        let closed_document = self.window.take(index).document.is_some();
        if closed_document
            && self.window.tabs.is_empty()
            && !self.window.quitting
            && self.others.iter().all(|w| w.tabs.is_empty())
        {
            self.window.tabs.push(Slot::new(self.window.id));
        }
    }

    /// Saves a document; asks for a name or a confirmation where necessary.
    fn save(&mut self, id: u64, confirmed: bool) {
        let Some(tab) = self.tab(id) else { return };
        tab.finish_typing();
        let status = tab.session.status();
        if status.busy.is_some() || status.phase != Phase::Ready {
            return;
        }
        if status.needs_name {
            self.save_as(id);
        } else if status.signed && status.modified && !confirmed {
            self.window.question = Some(Question::Signed { tab: id, name: tab.name(&status) });
        } else if status.modified {
            tab.session.save();
        }
    }

    fn save_as(&mut self, id: u64) {
        let Some(tab) = self.tab(id) else { return };
        tab.finish_typing();
        let status = tab.session.status();
        if status.busy.is_none() && status.phase == Phase::Ready {
            let damaged = status.needs_name && status.path.is_some();
            let suggestion = tab.suggestion(&status, if damaged { " (исправленный)" } else { "" });
            self.window.dialogs.ask(Purpose::SaveAs { tab: id }, Some(&suggestion));
        }
    }

    /// Carries out results of file dialogs.
    fn use_picked(&mut self, ctx: &Context) {
        for (purpose, mut files) in self.window.dialogs.take() {
            if files.is_empty() {
                // The user changed their mind, so nothing is closed either.
                self.window.quitting = false;
                self.window.documents_mut().for_each(|t| t.close_when_saved = false);
                continue;
            }
            match purpose {
                Purpose::Open => files.iter().for_each(|f| self.open(f)),
                Purpose::Join => {
                    files::sort_by_name(&mut files);
                    self.join(files);
                }
                Purpose::Insert { tab, before } => {
                    files::sort_by_name(&mut files);
                    if let Some(tab) = self.tab(tab) {
                        tab.session.insert_files(files, before);
                    }
                }
                Purpose::SaveAs { tab } => {
                    let other = self.tab_with(&files[0]).filter(|&(id, i)| {
                        id != self.window.id
                            || self.window.tabs[i].document.as_ref().is_some_and(|t| t.session.id() != tab)
                    });
                    if other.is_some() {
                        self.toast(ctx, "Файл с таким именем открыт в другой вкладке. Выберите другое имя.", true);
                    } else if let Some(tab) = self.tab(tab) {
                        tab.session.save_as(&files[0]);
                    }
                }
                Purpose::Picture { tab, page, at, replace, .. } => {
                    let source = PictureSource::File(files.remove(0));
                    let Some(tab) = self.tab(tab) else { continue };
                    match replace {
                        None => tab.session.add_picture(page, source, at),
                        Some((key, picture)) => {
                            if tab.diagram.is_some() {
                                tab.session.change_diagram(
                                    page,
                                    Change::Picture { replace: Some(picture as u32), source, at: Point::default() },
                                );
                            } else {
                                tab.session.replace_picture(page, key, picture, source);
                                tab.edit.await_replacement(&tab.session);
                            }
                        }
                    }
                }
                Purpose::Attach { tab } => {
                    if let Some(tab) = self.tab(tab) {
                        tab.session.attach_files(files);
                    }
                }
                Purpose::SaveFile { tab, file } => {
                    if self.tab_with(&files[0]).is_some() {
                        self.toast(ctx, "Файл с таким именем открыт в одной из вкладок. Выберите другое имя.", true);
                    } else if let Some(tab) = self.tab(tab) {
                        tab.session.save_file(file, &files[0]);
                    }
                }
                Purpose::Extract { tab, pages } => {
                    if self.tab_with(&files[0]).is_some() {
                        self.toast(ctx, "Файл с таким именем открыт в одной из вкладок. Выберите другое имя.", true);
                    } else if let Some(tab) = self.tab(tab) {
                        tab.session.extract(pages, &files[0]);
                    }
                }
            }
        }
    }

    fn use_answer(&mut self, ctx: &Context, answer: Answer) {
        self.window.question = None;
        match answer {
            Answer::OpenUrl(url) => ctx.open_url(egui::OpenUrl::new_tab(url)),
            Answer::SaveAndClose(id) => {
                if let Some(tab) = self.tab(id) {
                    tab.close_when_saved = true;
                }
                self.save(id, false);
            }
            Answer::CloseWithoutSaving(id) => {
                if let Some(index) = self.window.find(|t| t.session.id() == id) {
                    self.remove_tab(index);
                }
            }
            Answer::SaveAnyway(id) => self.save(id, true),
            Answer::SaveCopy(id) => self.save_as(id),
            Answer::Insert(id, insertion) => {
                if let Some(tab) = self.tab(id) {
                    tab.session.insert(insertion);
                }
            }
            Answer::Cancel => {
                self.window.quitting = false;
                self.window.documents_mut().for_each(|t| t.close_when_saved = false);
            }
        }
    }

    /// Tells the user what the documents report.
    fn use_notices(&mut self, ctx: &Context) {
        for index in 0..self.window.tabs.len() {
            let Some(tab) = &self.window.tabs[index].document else { continue };
            for notice in tab.session.take_notices() {
                let tab = self.window.tabs[index].document.as_deref_mut().unwrap();
                match notice {
                    Notice::Failed(action, reason) => {
                        tab.close_when_saved = false;
                        self.window.quitting = false;
                        let cancelled = reason.contains("saving was cancelled");
                        let text = if cancelled {
                            messages::explain(&reason)
                        } else {
                            format!("{}. {}", messages::failure(action), messages::explain(&reason))
                        };
                        self.toast(ctx, text, !cancelled);
                    }
                    Notice::Saved(path) => {
                        self.settings.remember(&path);
                        self.toast(ctx, "Сохранено", false);
                    }
                    Notice::Extracted(path) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        self.toast(ctx, format!("Страницы записаны в «{name}»"), false);
                    }
                    Notice::FileSaved(path) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        self.toast(ctx, format!("Файл сохранён: «{name}»"), false);
                    }
                    Notice::Printed(count) => {
                        let text = format!("Отправлено на принтер: {}", messages::page_count(count));
                        self.toast(ctx, text, false);
                    }
                    Notice::Inserted(first, count) => {
                        let pages = tab.session.status().pages;
                        if let Some(at) = pages.index_of_id(first) {
                            let end = (at + count).min(pages.len());
                            tab.thumbnails.select(pages.entries[at..end].iter().map(|e| e.id));
                            tab.view.go_to(at, 0.0);
                        }
                    }
                    Notice::PictureAdded(page) => {
                        if !tab.edit.active {
                            tab.edit.set_active(true, &tab.session);
                        }
                        tab.edit.await_picture(page);
                    }
                    Notice::PasswordNeeded { insertion, file, wrong } => {
                        let id = tab.session.id();
                        self.window.question =
                            Some(Question::Password { tab: id, insertion, file, wrong, text: String::new() });
                    }
                }
            }
        }
        // Documents that were only waiting to be saved.
        while let Some(index) = self.window.find(|t| {
            let status = t.session.status();
            t.close_when_saved && !status.modified && status.busy.is_none()
        }) {
            self.remove_tab(index);
        }
    }

    // ---- commands ----

    fn perform(&mut self, ctx: &Context, command: UiCommand) {
        match command {
            UiCommand::Open => return self.window.dialogs.ask(Purpose::Open, None),
            UiCommand::Join => return self.window.dialogs.ask(Purpose::Join, None),
            UiCommand::NewTab => {
                self.window.insert(self.window.tabs.len(), Slot::new(self.window.id));
                return;
            }
            UiCommand::CloseTab if !self.window.tabs.is_empty() => return self.close_tab(self.window.active),
            _ if self.window.document().is_none() => return,
            _ => {}
        }
        let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
        let id = tab.session.id();
        let status = tab.session.status();
        if status.phase != Phase::Ready {
            return;
        }
        // Text that is being edited has its own history; everything else begins with the text finished.
        match command {
            UiCommand::Undo | UiCommand::Redo if tab.diagram.as_ref().is_some_and(|d| d.is_typing()) => {
                if let Some(d) = &mut tab.diagram {
                    d.travel(command == UiCommand::Redo);
                }
                return;
            }
            UiCommand::Undo | UiCommand::Redo if tab.edit.is_typing() => {
                tab.edit.travel(command == UiCommand::Redo);
                return;
            }
            UiCommand::Find | UiCommand::SelectAll | UiCommand::Copy | UiCommand::Cut | UiCommand::Paste(None) => {}
            _ => tab.finish_typing(),
        }
        let pages = &status.pages;
        let chosen = tab.thumbnails.chosen(pages, tab.view.current_page());
        // New pages come behind the last chosen one.
        let behind = |page: Option<&PageId>| -> Option<PageId> {
            let at = pages.index_of_id(*page?)?;
            pages.entries.get(at + 1).map(|e| e.id)
        };
        match command {
            UiCommand::Open | UiCommand::Join | UiCommand::NewTab | UiCommand::CloseTab => {}
            UiCommand::Find => self.window.focus_search = true,
            UiCommand::Copy | UiCommand::Cut if tab.edit.flowing() => {
                let clipboard = self.window.clipboard.clone();
                tab.session.word_input(WordInput::Copy {
                    cut: command == UiCommand::Cut,
                    done: Box::new(move |text| {
                        *clipboard.lock() = Some(text);
                    }),
                });
            }
            UiCommand::SelectAll if tab.edit.flowing() => tab.session.word_input(WordInput::SelectAll),
            UiCommand::Copy | UiCommand::Cut if tab.edit.is_typing() => {
                if let Some(text) = tab.edit.take_marked(command == UiCommand::Cut, now(ctx)) {
                    ctx.copy_text(text);
                }
            }
            UiCommand::Copy => self.copy_selection(ctx),
            UiCommand::Cut => {}
            UiCommand::CopyText(text) => ctx.copy_text(text),
            UiCommand::SelectAll if tab.edit.is_typing() => tab.edit.select_all(),
            UiCommand::SelectAll => tab.view.select_all(),
            UiCommand::Paste(place) => {
                self.window.paste_at = place.map(|(page, at)| (id, page, at, now(ctx)));
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            UiCommand::Follow(link) => {
                if tab.view.follow(&link).is_none() && !link.uri.is_empty() {
                    self.window.question = Some(Question::OpenUrl(link.uri));
                }
            }
            UiCommand::SelectAllPages => tab.thumbnails.select(pages.entries.iter().map(|e| e.id)),
            _ if status.busy.is_some() => {}
            UiCommand::Save => self.save(id, false),
            UiCommand::SaveAs => self.save_as(id),
            UiCommand::Print if status.printing.is_some() => {
                self.toast(ctx, "Этот документ ещё печатается", false);
            }
            UiCommand::Print => {
                let all = pages.entries.iter().map(|e| e.id).collect();
                self.window.printing.open(id, Pages { all, current: tab.view.current_page(), chosen });
            }
            UiCommand::Edit => {
                if let Some(diagram) = &mut tab.diagram {
                    diagram.reset(&tab.session);
                }
                tab.edit.set_active(!tab.edit.active, &tab.session);
                if tab.edit.flowing()
                    && let Some(entry) = pages.entries.get(tab.view.current_page())
                {
                    tab.session.word_input(WordInput::Point(entry.id, tab.view.text_start(), Pick::Place));
                }
            }
            UiCommand::EditTextAt(page, at) if tab.diagram.is_some() => {
                tab.edit.active = true;
                tab.diagram.as_mut().unwrap().edit_at(&tab.session, &status, page, at);
            }
            UiCommand::AddTextAt(page, at) if tab.diagram.is_some() => {
                tab.edit.active = true;
                tab.session.change_diagram(page, Change::Add { kind: Kind::Text, at, text: String::new() });
            }
            UiCommand::EditTextAt(page, at) => {
                tab.edit.set_active(true, &tab.session);
                if tab.session.is_docx()
                    && pages.index_of_id(page).is_some_and(|i| !tab.session.word_has_objects(pages.entries[i].key))
                {
                    tab.session.word_input(WordInput::Point(page, at, Pick::Place));
                } else {
                    tab.edit.edit_text_at(page, at);
                }
            }
            UiCommand::AddTextAt(page, at) => {
                tab.edit.set_active(true, &tab.session);
                tab.edit.add_text_at(page, at);
            }
            UiCommand::AddPictureAt(page, at) => {
                self.window.dialogs.ask(
                    Purpose::Picture { tab: id, office: !tab.session.is_pdf(), page, at: Some(at), replace: None },
                    None,
                );
            }
            UiCommand::DeletePicture => tab.edit.delete_picture(&tab.session),
            UiCommand::OnPage(page, command) => {
                tab.thumbnails.select([page]);
                self.perform(ctx, *command);
            }
            UiCommand::AddPicture => {
                let (page, at) = tab.middle(&status);
                self.window
                    .dialogs
                    .ask(Purpose::Picture { tab: id, office: !tab.session.is_pdf(), page, at, replace: None }, None);
            }
            UiCommand::ReplacePicture => {
                let picture = tab
                    .diagram
                    .as_ref()
                    .and_then(|d| d.picture(&tab.session, &status))
                    .or_else(|| tab.edit.chosen_picture());
                if let Some((page, key, index)) = picture {
                    let replace = Some((key, index));
                    self.window.dialogs.ask(
                        Purpose::Picture { tab: id, office: !tab.session.is_pdf(), page, at: None, replace },
                        None,
                    );
                }
            }
            UiCommand::Undo => {
                tab.reveal_change = status.undo.is_some();
                tab.session.undo();
            }
            UiCommand::Redo => {
                tab.reveal_change = status.redo.is_some();
                tab.session.redo();
            }
            UiCommand::DeletePages => {
                let count = chosen.len();
                let all = count == pages.len();
                tab.session.delete_pages(chosen);
                if !all {
                    self.toast(ctx, format!("Удалено: {}. Вернуть — Ctrl+Z", messages::page_count(count)), false);
                }
            }
            UiCommand::RotatePages(quarters) => tab.session.rotate_pages(chosen, quarters),
            UiCommand::InsertBlank => tab.session.insert_blank(behind(chosen.last())),
            UiCommand::InsertFiles => {
                self.window
                    .dialogs
                    .ask(Purpose::Insert { tab: id, before: behind(chosen.last()) }, status.path.as_deref());
            }
            UiCommand::ExtractPages => {
                let suggestion = match chosen[..] {
                    [page] => format!(", стр. {}", pages.index_of_id(page).unwrap_or(0) + 1),
                    _ => " (часть)".into(),
                };
                let suggestion = tab.suggestion(&status, &suggestion);
                self.window.dialogs.ask(Purpose::Extract { tab: id, pages: chosen }, Some(&suggestion));
            }
            UiCommand::MovePages(before) => tab.session.move_pages(chosen, before),
            UiCommand::AttachFiles => self.window.dialogs.ask(Purpose::Attach { tab: id }, None),
            UiCommand::SaveFile(file, name) => {
                let folder = status.path.as_deref().and_then(Path::parent).unwrap_or(Path::new(""));
                self.window.dialogs.ask(Purpose::SaveFile { tab: id, file }, Some(&folder.join(name)));
            }
            UiCommand::DetachFile(key) => {
                let name = status.files.iter().find(|f| f.key == key).map(|f| f.name.clone()).unwrap_or_default();
                tab.session.detach_file(key);
                self.toast(ctx, format!("Удалён файл «{name}». Вернуть — Ctrl+Z"), false);
            }
        }
    }

    fn shortcuts(&mut self, ctx: &Context) {
        if self.window.blocked() || self.drag.is_some() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N)) {
            self.detach(None, None);
        }
        let backwards = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Tab));
        if backwards || ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Tab)) {
            let n = self.window.tabs.len();
            self.window.active = (self.window.active + if backwards { n - 1 } else { 1 }) % n;
        }
        for (modifiers, key, command) in SHORTCUTS {
            // A text field has its own history.
            let is_history = matches!(command, UiCommand::Undo | UiCommand::Redo);
            if is_history && ctx.text_edit_focused() {
                continue;
            }
            if ctx.input_mut(|i| i.consume_key(*modifiers, *key)) {
                self.perform(ctx, command.clone());
            }
        }
        let Some(tab) = self.window.document_mut() else { return };
        let pressed = |shortcut: &KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(shortcut));
        if pressed(&ZOOM_IN) || pressed(&ZOOM_IN_EQUALS) {
            tab.view.zoom_step(true);
        }
        if pressed(&ZOOM_OUT) {
            tab.view.zoom_step(false);
        }
        if pressed(&ZOOM_RESET) {
            tab.view.set_percent(100.0);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
            tab.step_hit(true);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F3)) {
            tab.step_hit(false);
        }
        if ctx.memory(|m| m.focused().is_some())
            || tab.edit.is_typing()
            || tab.diagram.as_ref().is_some_and(|d| d.is_typing())
        {
            return;
        }
        let pages_active = tab.pages_active && tab.panel == Some(Panel::Pages);
        if tab.edit.flowing() {
            // egui schedules Tab/arrow focus traversal before we see the key.
            // Leave it for the document cursor until a field or popup takes focus.
            if !egui::Popup::is_any_open(ctx) {
                ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
            let cut = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Cut)));
            if cut || ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                return self.perform(ctx, if cut { UiCommand::Cut } else { UiCommand::Copy });
            }
            // Text and navigation are consumed in order by the Word cursor.
            if !ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::PasteImage(_)))) {
                return;
            }
        }
        if pressed(&SELECT_ALL) {
            if pages_active {
                self.perform(ctx, UiCommand::SelectAllPages);
            } else {
                tab.view.select_all();
            }
        } else if pages_active && tab.session.is_pdf() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete))
        {
            self.perform(ctx, UiCommand::DeletePages);
        }
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
            self.copy_selection(ctx);
        }
        // Taken away: a text that begins with it must not receive it a second time.
        let is_paste = |e: &egui::Event| matches!(e, egui::Event::PasteImage(_) | egui::Event::Paste(_));
        let pasted = ctx.input_mut(|i| Some(i.events.remove(i.events.iter().position(is_paste)?)));
        if let Some(pasted) = pasted {
            self.paste(ctx, &pasted);
        }
    }

    /// Puts a picture or a text from the clipboard onto a page: where the menu was opened, or in the middle of the
    /// screen.
    fn paste(&mut self, ctx: &Context, pasted: &egui::Event) {
        let asked = self.window.paste_at.take();
        let Some(tab) = self.window.document_mut() else { return };
        let status = tab.session.status();
        if status.pages.is_empty() || status.busy.is_some() {
            return;
        }
        let asked = asked.filter(|(id, _, _, time)| *id == tab.session.id() && now(ctx) - time < 2.0);
        let place = asked.map(|(_, page, at, _)| (page, Some(at)));
        let (page, at) = place.unwrap_or_else(|| tab.middle(&status));
        let image = match pasted {
            egui::Event::PasteImage(image) => image,
            // A text only goes to a page that is being edited, or where it was sent to.
            egui::Event::Paste(text) if tab.edit.active || asked.is_some() => {
                if !tab.edit.active {
                    tab.edit.set_active(true, &tab.session);
                }
                let at = at.unwrap_or(Point::new(72.0, 72.0));
                if tab.diagram.is_some() {
                    return tab.session.change_diagram(page, Change::Add { kind: Kind::Text, at, text: text.clone() });
                }
                if tab.session.is_docx() {
                    if asked.is_some() {
                        tab.session.word_input(WordInput::Point(page, at, Pick::Place));
                    }
                    return tab.session.word_input(WordInput::Paste(text.clone()));
                }
                tab.edit.add_text_at(page, at);
                return tab.edit.insert(text, now(ctx));
            }
            _ => return,
        };
        let rgba: Vec<u8> = image.pixels().iter().flat_map(egui::Color32::to_srgba_unmultiplied).collect();
        let [width, height] = image.resolution().map(|s| s as u32);
        tab.session.add_picture(page, PictureSource::Pixels { width, height, rgba: Arc::new(rgba) }, at);
    }

    fn copy_selection(&mut self, ctx: &Context) {
        let tab = self.window.document().unwrap();
        let Some(selection) = tab.view.selection() else { return };
        let (first, last) = (selection.first(), selection.last());
        let status = tab.session.status();
        let details = status.pages.entries.get(first.page).and_then(|e| tab.session.page_details(e.key));
        if let (true, Some(details)) = (first.page == last.page, details) {
            let range = selection.on_page(first.page, details.text.chars.len());
            ctx.copy_text(selection::range_text(&details.text, range));
            return;
        }
        let (clipboard, wake) = (self.window.clipboard.clone(), self.window.wake.clone());
        tab.session.collect_text((first.page, first.index), (last.page, last.index), move |text| {
            *clipboard.lock() = Some(text);
            wake();
        });
    }

    /// Files dropped onto the pages of the side panel are inserted there, others are opened.
    fn use_dropped(&mut self, ctx: &Context) {
        let files = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>());
        if files.is_empty() {
            return;
        }
        let at = files::drag_position(ctx).unwrap_or(Pos2::ZERO);
        if let Some(tab) = self.window.document().filter(|t| {
            t.panel == Some(Panel::Pages) && t.session.is_pdf() && !files.iter().any(|f| is_vsdx(f) || is_docx(f))
        }) {
            let status = tab.session.status();
            let ready = status.phase == Phase::Ready && status.busy.is_none();
            let position = tab.thumbnails.drop_position(self.window.pages_area, at, status.pages.len());
            if let Some(position) = position.filter(|_| ready) {
                let before = status.pages.entries.get(position).map(|e| e.id);
                return tab.session.insert_files(files, before);
            }
        }
        let (pictures, documents): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| files::is_picture(f));
        documents.iter().for_each(|f| self.open(f));
        if pictures.is_empty() {
            return;
        }
        // Pictures land where they are dropped; without a document they become one.
        match self.page_under_files(at) {
            Some((page, place)) if documents.is_empty() => {
                let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
                tab.finish_typing();
                for picture in pictures {
                    tab.session.add_picture(page, PictureSource::File(picture), Some(place));
                }
            }
            _ => self.join(pictures),
        }
    }

    /// The page where pictures would land that are being dragged over the window.
    fn page_under_files(&self, at: Pos2) -> Option<(PageId, Point)> {
        let tab = self.window.document()?;
        let status = tab.session.status();
        let ready = status.phase == Phase::Ready && status.busy.is_none();
        let (page, place) = tab.view.locate_drop(at).filter(|_| ready)?;
        Some((status.pages.entries.get(page)?.id, place))
    }

    // ---- parts of the window ----

    fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.use_picked(&ctx);
        self.use_dropped(&ctx);
        let copied = self.window.clipboard.lock().take();
        if let Some(text) = copied {
            ctx.copy_text(text);
            self.toast(&ctx, "Текст скопирован", false);
        }
        self.cache.begin_frame(&ctx, &self.renderer, self.settings.paper);
        self.shortcuts(&ctx);
        let mut damaged = false;
        for tab in self.window.documents_mut() {
            let status = tab.session.status();
            tab.follow_changes(&status, &ctx);
            if status.info.was_repaired && status.phase == Phase::Ready {
                damaged |= !std::mem::replace(&mut tab.warned, true);
            }
        }
        if damaged {
            let text = "Файл повреждён. Показано то, что удалось прочитать; сохраните его под новым именем, чтобы \
                        исправить.";
            self.toast(&ctx, text, true);
        }
        self.use_notices(&ctx);
        self.quit(&ctx);
        if self.window.tabs.is_empty() {
            return;
        }
        self.window.pages_area = Rect::NOTHING;
        self.tab_bar(ui);
        if self.window.tabs.is_empty() {
            return;
        }
        if self.window.document().is_none() {
            self.renderer.clear_window(self.window.id.0.value());
            self.welcome(ui);
        } else {
            self.document(ui);
        }
        if let Some(question) = &mut self.window.question
            && let Some(answer) = question.show(&ctx)
        {
            self.use_answer(&ctx, answer);
        }
        if let Some((tab, job)) = self.window.printing.show(&ctx, self.print_output.as_ref())
            && let Some(tab) = self.tab(tab)
        {
            tab.session.print(job);
        }
        self.show_toasts(&ctx);
        self.drop_hint(&ctx);
        self.update_title(&ctx);
        self.window.documents_mut().for_each(|t| {
            if let Some(d) = &mut t.diagram {
                d.end_frame(&ctx);
            } else {
                t.edit.end_frame(&ctx);
            }
        });
    }

    fn update_title(&mut self, ctx: &Context) {
        let name = self.window.document().map(|t| t.title(&t.session.status()));
        let title = name.map_or_else(|| "kokodoc".to_owned(), |n| format!("{n} — kokodoc"));
        if title != self.window.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window.window_title = title;
        }
    }

    fn document(&mut self, ui: &mut Ui) {
        let Some(tab) = self.window.document() else { return };
        let status = tab.session.status();
        match &status.phase {
            Phase::Ready => {}
            Phase::Opening => {
                egui::CentralPanel::default()
                    .frame(Frame::new().inner_margin(8))
                    .show(ui, |ui| ui.centered_and_justified(|ui| ui.spinner()));
                return;
            }
            Phase::Failed(reason) => {
                self.failed(ui, &status, reason);
                return;
            }
            Phase::NeedsPassword { file, wrong } => {
                self.password(ui, file, *wrong);
                return;
            }
        }

        let mut commands = Vec::new();
        {
            let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
            if let Some(d) = &mut tab.diagram
                && let Some((page, id)) = tab.session.added_shape()
            {
                tab.edit.active = true;
                d.added(&tab.session, &status, page, id);
            }
        }
        self.toolbar(ui, &status, &mut commands);
        if self.window.document().unwrap().edit.active {
            let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
            let frame = Frame::new().inner_margin(Margin::symmetric(8, 4));
            egui::Panel::top("edit-bar").exact_size(40.0).frame(frame).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(diagram) = &mut tab.diagram {
                        ui.add_enabled_ui(status.busy.is_none(), |ui| {
                            diagram.bar(ui, &tab.session, &status, &mut commands)
                        });
                    } else {
                        tab.edit.bar(ui, &tab.session, &mut commands)
                    }
                });
            });
        }
        self.progress(ui, &status);
        let mut wanted = Vec::new();
        let mut actions = Vec::new();
        let files_at = if ui.input(|i| i.raw.hovered_files.is_empty()) { None } else { files::drag_position(ui.ctx()) };
        let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
        tab.follow_search();

        if let Some(panel) = tab.panel {
            let frame = Frame::new();
            let shown = egui::Panel::left("sidebar")
                .frame(frame)
                .resizable(true)
                .default_size(190.0)
                .size_range(164.0..=640.0)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (which, symbol, hint) in [
                            (Panel::Pages, icon::PAGES, "Страницы"),
                            (Panel::Contents, icon::CONTENTS, "Оглавление"),
                            (Panel::Search, icon::SEARCH, "Результаты поиска"),
                            (Panel::Files, icon::CLIP, "Прикреплённые файлы"),
                        ] {
                            if which == Panel::Files && !tab.session.is_pdf() {
                                continue;
                            }
                            if theme::icon_button(ui, symbol, hint, true, panel == which).clicked() {
                                tab.panel = Some(which);
                            }
                        }
                    });
                    ui.add_space(2.0);
                    match panel {
                        Panel::Pages => {
                            let view = PanelView {
                                session: &tab.session,
                                status: &status,
                                renderer: &self.renderer,
                                current: tab.view.current_page(),
                                visible: tab.view.visible_pages(),
                                active: tab.pages_active,
                                files_at: files_at.filter(|_| tab.session.is_pdf()),
                            };
                            let area = ui.available_rect_before_wrap();
                            let pressed = ui.input(|i| i.pointer.any_pressed());
                            if pressed && ui.rect_contains_pointer(area) {
                                tab.pages_active = true;
                            }
                            let (thumbs, clicked) = tab.thumbnails.show(ui, &view, &mut self.cache, &mut commands);
                            // Without the row of buttons above the pages.
                            if tab.session.is_pdf() {
                                self.window.pages_area =
                                    Rect::from_min_max(egui::pos2(area.left(), area.top() + 34.0), area.max);
                            }
                            if let Some(page) = clicked {
                                tab.view.go_to(page, 0.0);
                                if tab.edit.flowing()
                                    && let Some(entry) = status.pages.entries.get(page)
                                {
                                    tab.session.word_input(WordInput::Point(entry.id, Point::default(), Pick::Place));
                                }
                            }
                            return thumbs;
                        }
                        Panel::Contents => {
                            if let Some((page, y)) = tab.contents.show(ui, &status) {
                                tab.view.go_to(page, y);
                                if tab.edit.flowing()
                                    && let Some(entry) = status.pages.entries.get(page)
                                {
                                    tab.session.word_input(WordInput::Point(entry.id, Point::new(0., y), Pick::Place));
                                }
                            }
                        }
                        Panel::Files => sidebar::attached_files(ui, &status, &mut commands),
                        Panel::Search => {
                            let finder = &mut tab.finder;
                            let scroll = std::mem::take(&mut finder.scroll_list);
                            let current = finder.position();
                            if let Some(clicked) = sidebar::search_results(ui, finder.search.as_ref(), current, scroll)
                            {
                                finder.current = finder.search.as_ref().and_then(|s| s.place(clicked));
                                tab.show_hit();
                            }
                        }
                    }
                    Vec::new()
                });
            // Pages in the main view are more important than thumbnails.
            wanted = shown.inner;
        }
        if ui.input(|i| i.focused) {
            self.settings.panel = tab.panel;
        }

        let Tab { view, session, finder, edit, diagram, .. } = tab;
        let active = edit.active && status.busy.is_none();
        let edit = (active && diagram.is_none()).then_some(edit);
        let diagram = diagram.as_deref_mut().filter(|_| active);
        let highlights = |page: usize, key: PageKey| finder.highlights(session, page, key);
        let main = egui::CentralPanel::no_frame().show(ui, |ui| {
            view.show(ui, session, &status, &self.renderer, &mut self.cache, &highlights, edit, diagram, &mut actions)
        });
        let mut tiles = main.inner;
        tiles.extend(wanted);
        self.renderer.set_wanted_in(self.window.id.0.value(), session.shared(), tiles);
        for action in actions {
            match action {
                ViewAction::OpenUrl(url) => self.window.question = Some(Question::OpenUrl(url)),
                ViewAction::SaveFile(page, note, name) => {
                    commands.push(UiCommand::SaveFile(FileChoice::OnPage(page, note), name));
                }
                ViewAction::Pressed => tab.pages_active = false,
                ViewAction::Command(command) => commands.push(command),
            }
        }
        for command in commands {
            self.perform(ui.ctx(), command);
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, status: &Status, commands: &mut Vec<UiCommand>) {
        let focus_search = std::mem::take(&mut self.window.focus_search);
        let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
        let frame = Frame::new().inner_margin(Margin::symmetric(8, 5));
        let free = status.busy.is_none();
        // Narrow windows do without buttons that have an equivalent elsewhere.
        let width = ui.available_width();
        let (show_zoom, show_print, show_arrows) = (width > 980.0, width > 860.0, width > 800.0);
        egui::Panel::top("toolbar").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let shown = tab.panel.is_some();
                if theme::icon_button(ui, icon::PAGES, "Боковая панель", true, shown).clicked() {
                    tab.panel = if shown { None } else { Some(Panel::Pages) };
                }
                let mut button = |ui: &mut Ui, symbol: &str, hint: &str, enabled: bool, command: UiCommand| {
                    if theme::icon_button(ui, symbol, hint, enabled, false).clicked() {
                        commands.push(command);
                    }
                };
                button(ui, icon::OPEN, "Открыть файл (Ctrl+O)", true, UiCommand::Open);
                let can_save = free && (status.modified || status.needs_name || tab.has_typed());
                button(ui, icon::SAVE, "Сохранить (Ctrl+S)", can_save, UiCommand::Save);
                if show_print {
                    button(ui, icon::PRINT, "Печать (Ctrl+P)", free, UiCommand::Print);
                }
                theme::divider(ui);
                let hint = |what: &str, step: Option<_>, keys: &str| match step {
                    Some(step) => format!("{what}: {} ({keys})", messages::step(step)),
                    None => format!("{what} ({keys})"),
                };
                let undo = hint("Отменить", status.undo, "Ctrl+Z");
                let can_undo = if let Some(d) = tab.diagram.as_ref().filter(|d| d.is_typing()) {
                    d.can_travel(false)
                } else {
                    status.undo.is_some() || tab.edit.can_travel(false)
                };
                button(ui, icon::UNDO, &undo, free && can_undo, UiCommand::Undo);
                let redo = hint("Вернуть", status.redo, "Ctrl+Y");
                let can_redo = if let Some(d) = tab.diagram.as_ref().filter(|d| d.is_typing()) {
                    d.can_travel(true)
                } else {
                    status.redo.is_some() || tab.edit.can_travel(true)
                };
                button(ui, icon::REDO, &redo, free && can_redo, UiCommand::Redo);
                theme::divider(ui);
                let editing = tab.edit.active;
                let edit_hint = if tab.diagram.is_some() {
                    "Править схему (Ctrl+E)"
                } else {
                    "Править текст и картинки (Ctrl+E)"
                };
                if theme::icon_button(ui, icon::EDIT, edit_hint, free, editing).clicked() {
                    commands.push(UiCommand::Edit);
                }
                theme::divider(ui);
                tab.navigation(ui, status.pages.len(), show_arrows);
                theme::divider(ui);
                tab.zoom_controls(ui, show_zoom);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    more_menu(ui, status, commands, &tab.session);
                    tab.search_field(ui, focus_search, width > 720.0);
                });
            });
        });
    }

    /// Shows how far a long operation is.
    fn progress(&mut self, ui: &mut Ui, status: &Status) {
        if let Some(printing) = &status.printing {
            let (done, total) = printing.pages();
            let frame = Frame::new().inner_margin(Margin::symmetric(12, 6));
            egui::Panel::bottom("printing").frame(frame).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(format!("Печать: страница {} из {total}", (done + 1).min(total)));
                    ui.add(egui::ProgressBar::new(done as f32 / total.max(1) as f32).desired_width(260.0));
                    if ui.button("Отмена").clicked() {
                        printing.cancel();
                    }
                });
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
        let Some(busy) = &status.busy else {
            self.window.busy_since = None;
            return;
        };
        let since = *self.window.busy_since.get_or_insert(now(ui.ctx()));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
        if now(ui.ctx()) - since < 0.4 {
            return;
        }
        let tab = self.window.document().unwrap();
        let frame = Frame::new().inner_margin(Margin::symmetric(12, 6));
        egui::Panel::bottom("progress").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(messages::progress(busy.action));
                let written = busy.progress.written();
                if busy.expected > 0 && written > 0 {
                    let part = (written as f32 / busy.expected as f32).min(0.99);
                    ui.add(egui::ProgressBar::new(part).desired_width(260.0).show_percentage());
                } else {
                    ui.spinner();
                }
                if ui.button("Отмена").clicked() {
                    tab.session.cancel();
                }
            });
        });
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let mut command = None;
        egui::CentralPanel::default().frame(Frame::new().inner_margin(8)).show(ui, |ui| {
            let compact = ui.available_height() < 505.0;
            let space = if compact { 6.0 } else { ui.available_height() * 0.14 };
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(space);
                    if !compact {
                        ui.label(
                            RichText::new(icon::DOCUMENT)
                                .font(theme::icon_font(44.0))
                                .color(ui.visuals().hyperlink_color),
                        );
                        ui.add_space(6.0);
                    }
                    ui.label(theme::heading("kokodoc"));
                    ui.label(
                        RichText::new("Просмотр и правка PDF, документов Word и схем Visio").color(theme::weak(ui)),
                    );
                    ui.add_space(if compact { 4.0 } else { 16.0 });
                    for (symbol, text, what) in [
                        (icon::OPEN, "Открыть файл", UiCommand::Open),
                        (icon::JOIN, "Соединить файлы в один", UiCommand::Join),
                    ] {
                        let text = theme::icon_text(ui, symbol, text);
                        if ui.add(egui::Button::new(text).min_size(vec2(230.0, 38.0))).clicked() {
                            command = Some(what);
                        }
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("или перетащите PDF, DOCX или VSDX в это окно").small().color(theme::weak(ui)),
                    );
                    ui.add_space(if compact { 6.0 } else { 24.0 });
                    let recent = self.settings.recent.clone();
                    if recent.is_empty() {
                        return;
                    }
                    ui.label(RichText::new("Недавние файлы").font(theme::semibold(13.5)));
                    ui.add_space(4.0);
                    for path in recent.iter().take(8) {
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let button = egui::Button::new(name).frame(false).min_size(vec2(360.0, 26.0)).truncate();
                        if ui.add(button).on_hover_text(path.display().to_string()).clicked() {
                            self.open(path);
                        }
                    }
                });
            });
        });
        if let Some(command) = command {
            self.perform(ui.ctx(), command);
        }
    }

    fn failed(&mut self, ui: &mut Ui, status: &Status, reason: &str) {
        let mut close = false;
        egui::CentralPanel::default().frame(Frame::new().inner_margin(8)).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.28);
                ui.label(RichText::new(icon::WARNING).font(theme::icon_font(36.0)).color(theme::weak(ui)));
                ui.label(theme::heading("Файл не открылся"));
                if let Some(path) = &status.path {
                    ui.label(path.display().to_string());
                }
                ui.label(RichText::new(messages::explain(reason)).color(theme::weak(ui)));
                ui.add_space(10.0);
                close = ui.button("Закрыть вкладку").clicked();
            });
        });
        if close {
            self.close_tab(self.window.active);
        }
    }

    fn password(&mut self, ui: &mut Ui, file: &Path, wrong: bool) {
        let tab = self.window.tabs[self.window.active].document.as_deref_mut().unwrap();
        egui::CentralPanel::default().frame(Frame::new().inner_margin(8)).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.28);
                ui.label(RichText::new(icon::LOCK).font(theme::icon_font(32.0)).color(theme::weak(ui)));
                ui.label(theme::heading("Документ защищён паролем"));
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                ui.label(RichText::new(name).color(theme::weak(ui)));
                ui.add_space(8.0);
                let field = ui.add(theme::field(&mut tab.password, "Пароль").password(true).desired_width(240.0));
                // Before asking for the focus again: that would hide that Enter was pressed.
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.memory(|m| m.focused().is_none()) {
                    field.request_focus();
                }
                if wrong {
                    ui.colored_label(ui.visuals().error_fg_color, "Пароль не подошёл");
                }
                ui.add_space(4.0);
                if ui.button("Открыть").clicked() || enter {
                    tab.session.enter_password(&tab.password);
                    tab.password.clear();
                }
            });
        });
    }

    fn show_toasts(&mut self, ctx: &Context) {
        let now = now(ctx);
        self.window.toasts.retain(|t| t.until > now);
        if self.window.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0))
            .interactable(false)
            .show(ctx, |ui| {
                for toast in &self.window.toasts {
                    Frame::popup(ui.style()).inner_margin(Margin::symmetric(14, 9)).show(ui, |ui| {
                        ui.set_max_width(420.0);
                        let text = RichText::new(&toast.text);
                        let color = if toast.error { ui.visuals().error_fg_color } else { ui.visuals().text_color() };
                        ui.add(egui::Label::new(text.color(color)).wrap());
                    });
                }
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn drop_hint(&self, ctx: &Context) {
        if ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        let at = files::drag_position(ctx);
        let over_pages = at.is_some_and(|at| self.window.pages_area.contains(at));
        let pictures =
            ctx.input(|i| i.raw.hovered_files.iter().all(|f| f.path.as_deref().is_some_and(files::is_picture)));
        let on_page = pictures && at.is_some_and(|at| self.page_under_files(at).is_some());
        // The place among the pages is marked by the side panel itself.
        let (area, text) = if over_pages {
            let area = ctx.content_rect();
            (
                Rect::from_min_max(egui::pos2(self.window.pages_area.right(), area.top()), area.max),
                "Отпустите, чтобы вставить",
            )
        } else if on_page {
            (ctx.content_rect(), "Отпустите, чтобы добавить картинку на страницу")
        } else {
            (ctx.content_rect(), "Отпустите, чтобы открыть")
        };
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
        painter.rect_filled(area, 0.0, Color32::from_black_alpha(130));
        let font = FontId::proportional(26.0);
        painter.text(area.center(), egui::Align2::CENTER_CENTER, text, font, Color32::WHITE);
        // The position is asked from Windows: it does not announce movements.
        ctx.request_repaint_after(std::time::Duration::from_millis(30));
    }
}

/// Rarely needed commands.
fn more_menu(ui: &mut Ui, status: &Status, commands: &mut Vec<UiCommand>, session: &kokodoc_engine::session::Session) {
    let free = status.busy.is_none();
    let button = egui::Button::new(RichText::new(icon::MORE).font(theme::icon_font(16.0))).min_size(vec2(32.0, 32.0));
    let (response, _) =
        egui::containers::menu::MenuButton::from_button(button.frame_when_inactive(false)).ui(ui, |ui| {
            ui.set_min_width(290.0);
            let mut item = |ui: &mut Ui, symbol: &str, text: &str, keys: &str, command: UiCommand| {
                let button = egui::Button::new(theme::icon_text(ui, symbol, text)).shortcut_text(keys);
                if ui.add_enabled(free, button).clicked() {
                    commands.push(command);
                }
            };
            item(ui, icon::SAVE_AS, "Сохранить как…", "Ctrl+Shift+S", UiCommand::SaveAs);
            item(ui, icon::PRINT, "Печать…", "Ctrl+P", UiCommand::Print);
            if !session.is_pdf() {
                let label = if session.is_diagram() {
                    "Править схему"
                } else {
                    "Править текст и картинки"
                };
                item(ui, icon::EDIT, label, "Ctrl+E", UiCommand::Edit);
                item(ui, icon::PICTURE, "Добавить картинку…", "", UiCommand::AddPicture);
                return;
            }
            item(ui, icon::EXTRACT, "Сохранить страницы в новый файл…", "", UiCommand::ExtractPages);
            ui.separator();
            item(ui, icon::PAGE, "Вставить пустую страницу", "", UiCommand::InsertBlank);
            item(ui, icon::ADD, "Вставить страницы из файлов…", "", UiCommand::InsertFiles);
            item(ui, icon::JOIN, "Соединить файлы в новый документ…", "", UiCommand::Join);
            ui.separator();
            item(ui, icon::PICTURE, "Добавить картинку на страницу…", "", UiCommand::AddPicture);
            item(ui, icon::CLIP, "Прикрепить файлы к документу…", "", UiCommand::AttachFiles);
        });
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Другие действия"));
    response.on_hover_text("Другие действия");
}

pub fn now(ctx: &Context) -> f64 {
    ctx.input(|i| i.time)
}

impl Tab {
    fn navigation(&mut self, ui: &mut Ui, count: usize, show_arrows: bool) {
        let current = self.view.current_page();
        if show_arrows {
            if theme::icon_button(ui, icon::UP, "Предыдущая страница (←)", current > 0, false).clicked()
            {
                self.view.go_to(current - 1, 0.0);
            }
            if theme::icon_button(ui, icon::DOWN, "Следующая страница (→)", current + 1 < count, false).clicked()
            {
                self.view.go_to(current + 1, 0.0);
            }
        }
        let mut text = self.page_field.clone().unwrap_or_else(|| (current + 1).to_string());
        let digits = count.to_string().len().max(2);
        let field = ui.add(
            TextEdit::singleline(&mut text)
                .id(egui::Id::unique("page-number"))
                .desired_width(digits as f32 * 9.0 + 22.0)
                .align(egui::Align2::CENTER_CENTER),
        );
        if field.gained_focus() {
            select_all_text(ui, &field, text.chars().count());
        }
        if field.has_focus() {
            self.page_field = Some(text);
        } else if let Some(text) = self.page_field.take()
            && field.lost_focus()
            && ui.input(|i| i.key_pressed(Key::Enter))
            && let Ok(page) = text.trim().parse::<usize>()
        {
            self.view.go_to(page.clamp(1, count) - 1, 0.0);
        }
        ui.label(RichText::new(format!("из {count}")).color(theme::weak(ui)));
    }

    fn zoom_controls(&mut self, ui: &mut Ui, show_buttons: bool) {
        if show_buttons && theme::icon_button(ui, icon::ZOOM_OUT, "Мельче (Ctrl+−)", true, false).clicked() {
            self.view.zoom_step(false);
        }
        let value = self.view.percent();
        let percent = if self.diagram.is_some() && value < 10. {
            format!("{value:.1} %").replace('.', ",")
        } else {
            format!("{value:.0} %")
        };
        egui::containers::menu::MenuButton::new(percent).ui(ui, |ui| {
            ui.set_min_width(150.0);
            if ui.button("По ширине окна").clicked() {
                self.view.set_mode(ZoomMode::FitWidth);
            }
            if ui.button("Страница целиком").clicked() {
                self.view.set_mode(ZoomMode::FitPage);
            }
            ui.separator();
            for p in [50.0, 75.0, 100.0, 125.0, 150.0, 200.0, 400.0, 800.0] {
                if ui.button(format!("{p:.0} %")).clicked() {
                    self.view.set_percent(p);
                }
            }
        });
        if show_buttons {
            if theme::icon_button(ui, icon::ZOOM_IN, "Крупнее (Ctrl++)", true, false).clicked() {
                self.view.zoom_step(true);
            }
            let fits = self.view.mode == ZoomMode::FitWidth;
            if theme::icon_button(ui, icon::FIT_WIDTH, "По ширине окна", true, fits).clicked() {
                self.view.set_mode(ZoomMode::FitWidth);
            }
        }
    }
}
