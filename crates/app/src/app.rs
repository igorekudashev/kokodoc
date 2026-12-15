//! The application window: tabs, toolbar, dialogs, keyboard shortcuts.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Color32, Context, FontId, Frame, Key, KeyboardShortcut, Layout, Margin, Modifiers, RichText, Sense,
    TextEdit, Ui, vec2,
};
use koko_engine::pages::PageKey;
use koko_engine::pdf::Quad;
use koko_engine::render::Renderer;
use koko_engine::search::{Place, Query, Search};
use koko_engine::session::{Notice, Phase, Session, Status};

use crate::selection;
use crate::settings::Settings;
use crate::sidebar::{self, Contents, Panel, Thumbnails};
use crate::theme::{self, icon};
use crate::tiles::TileCache;
use crate::view::{PageView, ViewAction, ZoomMode};

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const CLOSE_TAB: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::W);
const FIND: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::F);
const SELECT_ALL: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::A);
const ZOOM_IN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Plus);
const ZOOM_IN_EQUALS: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Equals);
const ZOOM_OUT: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Minus);
const ZOOM_RESET: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::Num0);

/// Search state of a tab.
#[derive(Default)]
struct Finder {
    text: String,
    search: Option<Arc<Search>>,
    /// The highlighted result.
    current: Option<Place>,
    /// Jump to the first result as soon as it is found; the page the search started from.
    jump_from: Option<usize>,
    /// The current result has to be scrolled into view once its position on the page is known.
    reveal: bool,
    scroll_list: bool,
}

struct Tab {
    session: Session,
    view: PageView,
    thumbnails: Thumbnails,
    contents: Contents,
    finder: Finder,
    panel: Option<Panel>,
    password: String,
    page_field: Option<String>,
}

impl Tab {
    fn title(&self, status: &Status) -> String {
        let name = status.path.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
        let name = name.unwrap_or_else(|| "Новый документ".into());
        if status.modified { format!("{name} •") } else { name }
    }
}

/// Message in the corner that disappears by itself.
struct Toast {
    text: String,
    error: bool,
    until: f64,
}

pub struct App {
    renderer: Renderer,
    wake: Arc<dyn Fn() + Send + Sync>,
    tabs: Vec<Tab>,
    active: usize,
    cache: TileCache,
    settings: Settings,
    toasts: Vec<Toast>,
    focus_search: bool,
    /// Link waiting for confirmation.
    open_url: Option<String>,
    /// Text collected in the background for the clipboard.
    clipboard: Arc<Mutex<Option<String>>>,
    /// Result of a file dialog, which runs on its own thread.
    picked: Arc<Mutex<Vec<PathBuf>>>,
}

impl App {
    pub fn new(ctx: &Context, files: Vec<PathBuf>, settings: Settings) -> Self {
        theme::install(ctx);
        // Ctrl+plus changes the size of the page, not of the whole interface.
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let repaint = ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || repaint.request_repaint());
        let for_renderer = wake.clone();
        let mut app = Self {
            renderer: Renderer::new(move || for_renderer()),
            wake,
            tabs: Vec::new(),
            active: 0,
            cache: TileCache::default(),
            settings,
            toasts: Vec::new(),
            focus_search: false,
            open_url: None,
            clipboard: Arc::default(),
            picked: Arc::default(),
        };
        for file in files {
            app.open(&file);
        }
        app
    }

    pub fn open(&mut self, path: &Path) {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        // A file that is already open is brought to the front.
        if let Some(at) = self.tabs.iter().position(|t| t.session.status().path.as_deref() == Some(&path)) {
            self.active = at;
            return;
        }
        self.settings.remember(&path);
        let session = Session::open(&path, &self.renderer, self.wake.clone());
        self.tabs.push(Tab {
            session,
            view: PageView::default(),
            thumbnails: Thumbnails::default(),
            contents: Contents::default(),
            finder: Finder::default(),
            panel: self.settings.panel,
            password: String::new(),
            page_field: None,
        });
        self.active = self.tabs.len() - 1;
    }

    fn open_dialog(&self) {
        let (picked, wake) = (self.picked.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let dialog = rfd::FileDialog::new().set_title("Открыть PDF").add_filter("Документы PDF", &["pdf"]);
            if let Some(files) = dialog.pick_files() {
                picked.lock().unwrap().extend(files);
                wake();
            }
        });
    }

    /// Shows a page of the current document, counted from 1. Used by automatic tests.
    pub fn go_to_page(&mut self, page: usize) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.view.go_to(page - 1, 0.0);
        }
    }

    /// Number of search results in the current document. Used by automatic tests.
    pub fn hit_count(&self) -> usize {
        self.tabs.get(self.active).and_then(|t| t.finder.search.as_ref()).map_or(0, |s| s.hit_count())
    }

    /// Whether everything on screen is final. Used by automatic tests.
    pub fn is_settled(&self) -> bool {
        let searching = self.tabs.iter().any(|t| t.finder.search.as_ref().is_some_and(|s| !s.is_finished()));
        let opening = self.tabs.iter().any(|t| t.session.status().phase == Phase::Opening);
        self.renderer.is_idle() && !searching && !opening
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // Panels leave gaps of one pixel between them.
        ui.painter().rect_filled(ctx.content_rect(), 0.0, ui.visuals().panel_fill);
        let picked = std::mem::take(&mut *self.picked.lock().unwrap());
        let dropped = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>());
        for file in picked.into_iter().chain(dropped) {
            self.open(&file);
        }
        if let Some(text) = self.clipboard.lock().unwrap().take() {
            ctx.copy_text(text);
            self.toasts
                .push(Toast { text: "Текст скопирован".into(), error: false, until: now(&ctx) + 2.5 });
        }
        self.cache.begin_frame(&ctx, &self.renderer);
        self.shortcuts(&ctx);

        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() {
            self.welcome(ui);
        } else {
            self.tab_bar(ui);
            self.document(ui);
        }
        self.url_dialog(&ctx);
        self.show_toasts(&ctx);
        self.drop_hint(&ctx);
    }

    fn shortcuts(&mut self, ctx: &Context) {
        let pressed = |shortcut: &KeyboardShortcut| ctx.input_mut(|i| i.consume_shortcut(shortcut));
        if pressed(&OPEN) {
            self.open_dialog();
        }
        if self.tabs.is_empty() {
            return;
        }
        if pressed(&CLOSE_TAB) {
            self.close_tab(self.active);
            return;
        }
        if pressed(&FIND) {
            self.focus_search = true;
        }
        let editing_text = ctx.memory(|m| m.focused().is_some());
        let tab = &mut self.tabs[self.active];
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
        if !editing_text {
            if pressed(&SELECT_ALL) {
                tab.view.select_all();
            }
            if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
                self.copy_selection(ctx);
            }
        }
    }

    fn copy_selection(&mut self, ctx: &Context) {
        let tab = &self.tabs[self.active];
        let Some(selection) = tab.view.selection() else { return };
        let (first, last) = (selection.first(), selection.last());
        let status = tab.session.status();
        let details = status.pages.entries.get(first.page).and_then(|e| tab.session.page_details(e.key));
        if let (true, Some(details)) = (first.page == last.page, details) {
            let range = selection.on_page(first.page, details.text.chars.len());
            ctx.copy_text(selection::range_text(&details.text, range));
            return;
        }
        let (clipboard, wake) = (self.clipboard.clone(), self.wake.clone());
        tab.session.collect_text((first.page, first.index), (last.page, last.index), move |text| {
            *clipboard.lock().unwrap() = Some(text);
            wake();
        });
    }

    fn close_tab(&mut self, index: usize) {
        self.tabs.remove(index);
        if self.active > index || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
    }

    // ---- parts of the window ----

    fn tab_bar(&mut self, ui: &mut Ui) {
        let (mut close, mut activate) = (None, None);
        let fill = if ui.visuals().dark_mode { Color32::from_gray(24) } else { Color32::from_gray(234) };
        egui::Panel::top("tabs")
            .frame(Frame::new().fill(fill).inner_margin(Margin { left: 6, right: 6, top: 5, bottom: 0 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let status = tab.session.status();
                        let title = tab.title(&status);
                        let is_active = i == self.active;
                        let galley =
                            ui.painter().layout(title, FontId::proportional(13.0), ui.visuals().text_color(), 220.0);
                        let galley = if galley.rows.len() > 1 {
                            let mut job = egui::text::LayoutJob::simple_singleline(
                                tab.title(&status),
                                FontId::proportional(13.0),
                                ui.visuals().text_color(),
                            );
                            job.wrap = egui::text::TextWrapping::truncate_at_width(220.0);
                            ui.painter().layout_job(job)
                        } else {
                            galley
                        };
                        let width = galley.size().x + 46.0;
                        let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
                        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Tab, true, tab.title(&status)));
                        let background = if is_active {
                            ui.visuals().panel_fill
                        } else if response.hovered() {
                            ui.visuals().widgets.hovered.weak_bg_fill
                        } else {
                            Color32::TRANSPARENT
                        };
                        let corners = egui::CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
                        ui.painter().rect_filled(rect, corners, background);
                        let text_at = egui::pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
                        ui.painter().galley(text_at, galley, ui.visuals().text_color());
                        let cross = egui::Rect::from_center_size(
                            egui::pos2(rect.right() - 17.0, rect.center().y),
                            vec2(20.0, 20.0),
                        );
                        let cross_response = ui
                            .interact(cross, response.id.with("close"), Sense::click())
                            .on_hover_text("Закрыть (Ctrl+W)");
                        if cross_response.hovered() {
                            ui.painter().rect_filled(cross, 4.0, ui.visuals().widgets.active.weak_bg_fill);
                        }
                        ui.painter().text(
                            cross.center(),
                            egui::Align2::CENTER_CENTER,
                            icon::CLOSE,
                            theme::icon_font(9.0),
                            theme::weak(ui),
                        );
                        if cross_response.clicked() || response.middle_clicked() {
                            close = Some(i);
                        } else if response.clicked() {
                            activate = Some(i);
                        }
                        if let Some(path) = &status.path {
                            response.on_hover_text(path.display().to_string());
                        }
                    }
                    if theme::icon_button_sized(ui, icon::ADD, "Открыть файл (Ctrl+O)", true, false, 28.0).clicked()
                    {
                        self.open_dialog();
                    }
                });
            });
        if let Some(i) = activate {
            self.active = i;
        }
        if let Some(i) = close {
            self.close_tab(i);
        }
    }

    fn document(&mut self, ui: &mut Ui) {
        if self.tabs.is_empty() {
            return;
        }
        let active = self.active;
        let status = self.tabs[active].session.status();
        for notice in self.tabs[active].session.take_notices() {
            let (text, error) = match notice {
                Notice::Info(text) => (text, false),
                Notice::Failed(title, reason) => (format!("{title}: {reason}"), true),
            };
            self.toasts.push(Toast { text, error, until: now(ui.ctx()) + if error { 8.0 } else { 3.5 } });
        }
        match &status.phase {
            Phase::Ready => {}
            Phase::Opening => {
                egui::CentralPanel::default().show(ui, |ui| ui.centered_and_justified(|ui| ui.spinner()));
                return;
            }
            Phase::Failed(reason) => {
                self.failed(ui, &status, reason);
                return;
            }
            Phase::NeedsPassword { wrong } => {
                self.password(ui, &status, *wrong);
                return;
            }
        }

        self.toolbar(ui, &status);
        let mut wanted = Vec::new();
        let mut actions = Vec::new();
        let tab = &mut self.tabs[active];
        tab.follow_search();

        if let Some(panel) = tab.panel {
            let frame = Frame::new().fill(ui.visuals().panel_fill);
            let shown = egui::Panel::left("sidebar")
                .frame(frame)
                .resizable(true)
                .default_size(190.0)
                .size_range(150.0..=640.0)
                .show(ui, |ui| {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (which, symbol, hint) in [
                            (Panel::Pages, icon::PAGES, "Страницы"),
                            (Panel::Contents, icon::CONTENTS, "Оглавление"),
                            (Panel::Search, icon::SEARCH, "Результаты поиска"),
                        ] {
                            if theme::icon_button(ui, symbol, hint, true, panel == which).clicked() {
                                tab.panel = Some(which);
                            }
                        }
                    });
                    ui.add_space(2.0);
                    match panel {
                        Panel::Pages => {
                            let current = tab.view.current_page();
                            let (thumbs, clicked) = tab.thumbnails.show(
                                ui,
                                &tab.session,
                                &status,
                                &self.renderer,
                                &mut self.cache,
                                current,
                            );
                            if let Some(page) = clicked {
                                tab.view.go_to(page, 0.0);
                            }
                            return thumbs;
                        }
                        Panel::Contents => {
                            if let Some((page, y)) = tab.contents.show(ui, &status) {
                                tab.view.go_to(page, y);
                            }
                        }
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
        self.settings.panel = tab.panel;

        let Tab { view, session, finder, .. } = tab;
        let highlights = |page: usize, key: PageKey| finder.highlights(session, page, key);
        let main = egui::CentralPanel::no_frame()
            .show(ui, |ui| view.show(ui, session, &status, &self.renderer, &mut self.cache, &highlights, &mut actions));
        let mut tiles = main.inner;
        tiles.extend(wanted);
        self.renderer.set_wanted(session.shared(), tiles);
        for action in actions {
            match action {
                ViewAction::OpenUrl(url) => self.open_url = Some(url),
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui, status: &Status) {
        let focus_search = std::mem::take(&mut self.focus_search);
        let mut open = false;
        let tab = &mut self.tabs[self.active];
        let frame = Frame::new().fill(ui.visuals().panel_fill).inner_margin(Margin::symmetric(8, 5));
        egui::Panel::top("toolbar").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let shown = tab.panel.is_some();
                if theme::icon_button(ui, icon::PAGES, "Боковая панель", true, shown).clicked() {
                    tab.panel = if shown { None } else { Some(Panel::Pages) };
                }
                open = theme::icon_button(ui, icon::OPEN, "Открыть файл (Ctrl+O)", true, false).clicked();
                theme::divider(ui);

                // Page navigation.
                let (current, count) = (tab.view.current_page(), status.pages.len());
                if theme::icon_button(ui, icon::UP, "Предыдущая страница (←)", current > 0, false).clicked()
                {
                    tab.view.go_to(current - 1, 0.0);
                }
                if theme::icon_button(ui, icon::DOWN, "Следующая страница (→)", current + 1 < count, false).clicked()
                {
                    tab.view.go_to(current + 1, 0.0);
                }
                let mut text = tab.page_field.clone().unwrap_or_else(|| (current + 1).to_string());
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
                    tab.page_field = Some(text);
                } else if let Some(text) = tab.page_field.take()
                    && field.lost_focus()
                    && ui.input(|i| i.key_pressed(Key::Enter))
                    && let Ok(page) = text.trim().parse::<usize>()
                {
                    tab.view.go_to(page.clamp(1, count) - 1, 0.0);
                }
                ui.label(RichText::new(format!("из {count}")).color(theme::weak(ui)));
                theme::divider(ui);

                // Zoom.
                if theme::icon_button(ui, icon::ZOOM_OUT, "Мельче (Ctrl+−)", true, false).clicked() {
                    tab.view.zoom_step(false);
                }
                let percent = format!("{:.0} %", tab.view.percent());
                egui::containers::menu::MenuButton::new(percent).ui(ui, |ui| {
                    ui.set_min_width(150.0);
                    if ui.button("По ширине окна").clicked() {
                        tab.view.set_mode(ZoomMode::FitWidth);
                    }
                    if ui.button("Страница целиком").clicked() {
                        tab.view.set_mode(ZoomMode::FitPage);
                    }
                    ui.separator();
                    for p in [50.0, 75.0, 100.0, 125.0, 150.0, 200.0, 400.0, 800.0] {
                        if ui.button(format!("{p:.0} %")).clicked() {
                            tab.view.set_percent(p);
                        }
                    }
                });
                if theme::icon_button(ui, icon::ZOOM_IN, "Крупнее (Ctrl++)", true, false).clicked() {
                    tab.view.zoom_step(true);
                }
                if theme::icon_button(ui, icon::FIT_WIDTH, "По ширине окна", true, tab.view.mode == ZoomMode::FitWidth)
                    .clicked()
                {
                    tab.view.set_mode(ZoomMode::FitWidth);
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| tab.search_field(ui, focus_search));
            });
        });
        if open {
            self.open_dialog();
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.16).max(20.0));
                ui.label(RichText::new(icon::DOCUMENT).font(theme::icon_font(44.0)).color(theme::ACCENT));
                ui.add_space(6.0);
                ui.label(theme::heading("koko-pdf"));
                ui.label(RichText::new("Просмотр и правка PDF").color(theme::weak(ui)));
                ui.add_space(16.0);
                let text = theme::icon_text(ui, icon::OPEN, "Открыть файл");
                if ui.add(egui::Button::new(text).min_size(vec2(200.0, 38.0))).clicked() {
                    self.open_dialog();
                }
                ui.add_space(4.0);
                ui.label(RichText::new("или перетащите PDF в это окно").small().color(theme::weak(ui)));
                ui.add_space(26.0);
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
    }

    fn failed(&mut self, ui: &mut Ui, status: &Status, reason: &str) {
        let mut close = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.28);
                ui.label(RichText::new(icon::WARNING).font(theme::icon_font(36.0)).color(theme::weak(ui)));
                ui.label(theme::heading("Файл не открылся"));
                if let Some(path) = &status.path {
                    ui.label(path.display().to_string());
                }
                ui.label(RichText::new(crate::messages::explain(reason)).color(theme::weak(ui)));
                ui.add_space(10.0);
                close = ui.button("Закрыть вкладку").clicked();
            });
        });
        if close {
            self.close_tab(self.active);
        }
    }

    fn password(&mut self, ui: &mut Ui, status: &Status, wrong: bool) {
        let tab = &mut self.tabs[self.active];
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.28);
                ui.label(RichText::new(icon::LOCK).font(theme::icon_font(32.0)).color(theme::weak(ui)));
                ui.label(theme::heading("Документ защищён паролем"));
                ui.label(RichText::new(tab.title(status)).color(theme::weak(ui)));
                ui.add_space(8.0);
                let field = ui.add(
                    TextEdit::singleline(&mut tab.password).password(true).hint_text("Пароль").desired_width(240.0),
                );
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

    fn url_dialog(&mut self, ctx: &Context) {
        let Some(url) = self.open_url.clone() else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("open-url")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(RichText::new("Открыть ссылку в браузере?").font(theme::semibold(16.0)));
            ui.add_space(4.0);
            ui.add(egui::Label::new(&url).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Открыть").clicked() {
                    answer = Some(true);
                }
                if ui.button("Отмена").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() {
            answer = Some(false);
        }
        if let Some(open) = answer {
            if open {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            self.open_url = None;
        }
    }

    fn show_toasts(&mut self, ctx: &Context) {
        let now = now(ctx);
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0))
            .interactable(false)
            .show(ctx, |ui| {
                for toast in &self.toasts {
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
        let area = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
        painter.rect_filled(area, 0.0, Color32::from_black_alpha(130));
        painter.text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            "Отпустите, чтобы открыть",
            FontId::proportional(26.0),
            Color32::WHITE,
        );
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        App::ui(self, ui);
        let (size, maximized) = ui.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map(|r| r.size()), v.maximized.unwrap_or(false))
        });
        self.settings.maximized = maximized;
        if let Some(size) = size.filter(|_| !maximized) {
            self.settings.window = Some((size.x, size.y));
        }
    }

    fn on_exit(&mut self) {
        self.settings.save();
        self.renderer.shutdown();
    }
}

fn now(ctx: &Context) -> f64 {
    ctx.input(|i| i.time)
}

/// Selects the whole text of a field that just got the focus.
fn select_all_text(ui: &Ui, field: &egui::Response, length: usize) {
    if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), field.id) {
        let range = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(length));
        state.cursor.set_char_range(Some(range));
        state.store(ui.ctx(), field.id);
    }
}

impl Tab {
    fn search_field(&mut self, ui: &mut Ui, focus: bool) {
        let finder = &mut self.finder;
        let count = finder.search.as_ref().map_or(0, |s| s.hit_count());
        if theme::icon_button(ui, icon::DOWN, "Следующее совпадение (F3)", count > 0, false).clicked()
        {
            self.step_hit(true);
            return;
        }
        if theme::icon_button(ui, icon::UP, "Предыдущее совпадение (Shift+F3)", count > 0, false).clicked()
        {
            self.step_hit(false);
            return;
        }
        let finder = &mut self.finder;
        if finder.search.is_some() {
            let position = finder.position().map_or_else(|| "–".to_owned(), |p| (p + 1).to_string());
            ui.label(RichText::new(format!("{position} / {count}")).color(theme::weak(ui)));
        }
        let field = ui.add(
            TextEdit::singleline(&mut finder.text)
                .id(egui::Id::unique("search"))
                .hint_text("Найти (Ctrl+F)")
                .desired_width(190.0),
        );
        if focus {
            field.request_focus();
            select_all_text(ui, &field, finder.text.chars().count());
        }
        if field.changed() {
            self.start_search();
        }
        if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let back = ui.input(|i| i.modifiers.shift);
            self.step_hit(!back);
            field.request_focus();
        }
    }

    fn start_search(&mut self) {
        let finder = &mut self.finder;
        if let Some(old) = finder.search.take() {
            old.stop();
        }
        finder.current = None;
        // One letter matches almost everything; wait for the second one.
        let query = Query::new(&finder.text).filter(|_| finder.text.trim().chars().count() > 1);
        if let Some(query) = query {
            let from = self.view.current_page();
            finder.search = Some(self.session.search(query, from));
            finder.jump_from = Some(from);
            if self.panel.is_some() {
                self.panel = Some(Panel::Search);
            }
        }
    }

    /// Jumps to the first result once it is known.
    fn follow_search(&mut self) {
        if let (Some(from), Some(search)) = (self.finder.jump_from, self.finder.search.clone()) {
            let wrapped = || if search.is_finished() { search.first_from(0) } else { None };
            if let Some(place) = search.first_from(from).or_else(wrapped) {
                self.finder.current = Some(place);
                self.finder.jump_from = None;
                self.finder.scroll_list = true;
                self.show_hit();
            } else if search.is_finished() {
                self.finder.jump_from = None;
            }
        }
        if self.finder.reveal {
            self.reveal_hit();
        }
    }

    fn step_hit(&mut self, forward: bool) {
        let Some(search) = &self.finder.search else { return };
        let count = search.hit_count();
        if count == 0 {
            return;
        }
        let position = match self.finder.current.map(|c| search.position(c)) {
            None => 0,
            Some(p) if forward => (p + 1) % count,
            Some(p) => (p + count - 1) % count,
        };
        self.finder.current = search.place(position);
        self.finder.scroll_list = true;
        self.show_hit();
    }

    /// Scrolls to the current result: first to its page, then to the exact place.
    fn show_hit(&mut self) {
        self.finder.reveal = true;
        self.reveal_hit();
        if let (true, Some(place)) = (self.finder.reveal, self.finder.current) {
            self.view.go_to(place.page, 0.0);
        }
    }

    fn reveal_hit(&mut self) {
        let finder = &self.finder;
        let found = finder.current.and_then(|place| {
            let search = finder.search.as_ref()?;
            Some((place, search.key(place)?, search))
        });
        let Some((place, key, search)) = found else {
            self.finder.reveal = false;
            return;
        };
        let Some(details) = self.session.page_details(key) else { return };
        let quads = search.query.locate(&details.text);
        self.finder.reveal = false;
        if let Some(quad) = quads.get(place.number).and_then(|q| q.first()) {
            self.view.reveal(place.page, &quad.bounds());
        }
    }
}

impl Finder {
    /// Position of the current result in the list.
    fn position(&self) -> Option<usize> {
        Some(self.search.as_ref()?.position(self.current?))
    }

    /// Coloured marks for results on a page.
    fn highlights(&self, session: &Session, page: usize, key: PageKey) -> Vec<(Quad, Color32)> {
        let Some(search) = &self.search else { return Vec::new() };
        if search.key(Place { page, number: 0 }) != Some(key) {
            return Vec::new();
        }
        let Some(details) = session.page_details(key) else { return Vec::new() };
        let mut marks = Vec::new();
        for (number, quads) in search.query.locate(&details.text).into_iter().enumerate() {
            let color = if self.current == Some(Place { page, number }) {
                Color32::from_rgba_unmultiplied(0xFF, 0x8A, 0x00, 130)
            } else {
                Color32::from_rgba_unmultiplied(0xFF, 0xD6, 0x00, 100)
            };
            marks.extend(quads.into_iter().map(|q| (q, color)));
        }
        marks
    }
}
