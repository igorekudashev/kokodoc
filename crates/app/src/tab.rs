//! One open document: its views, search and the state of its panels.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, Color32, Key, RichText, Ui};
use kokodoc_engine::pages::{PageId, PageKey, PageTable};
use kokodoc_engine::pdf::{Point, Quad};
use kokodoc_engine::search::{Place, Query, Search};
use kokodoc_engine::session::{Session, Status};

use crate::edit::EditMode;
use crate::sidebar::{Contents, Panel, Thumbnails};
use crate::theme::{self, icon};
use crate::view::PageView;

/// Search state of a tab.
#[derive(Default)]
pub struct Finder {
    pub text: String,
    pub search: Option<Arc<Search>>,
    /// The highlighted result.
    pub current: Option<Place>,
    /// Jump to the closest result as soon as it is found.
    jump: bool,
    /// The page where the user began to look, and where the search has moved the view since. Every letter starts
    /// a new search, but all of them from the same page, unless the user moves the view.
    origin: Option<(usize, f64)>,
    /// The current result has to be scrolled into view once its position on the page is known.
    reveal: bool,
    pub scroll_list: bool,
}

pub struct Tab {
    pub session: Session,
    pub(crate) diagram: Option<Box<crate::diagram::DiagramEdit>>,
    pub view: PageView,
    pub thumbnails: Thumbnails,
    pub contents: Contents,
    pub finder: Finder,
    pub edit: EditMode,
    pub panel: Option<Panel>,
    pub password: String,
    pub page_field: Option<String>,
    /// Keys like Delete concern the pages in the side panel, not the main view.
    pub pages_active: bool,
    /// Close the document as soon as it is saved.
    pub close_when_saved: bool,
    /// The last step was undone or redone: show the place that has changed.
    pub reveal_change: bool,
    /// The user has been told that the file is damaged.
    pub warned: bool,
    /// Name proposed for a new document.
    pub suggested_name: String,
    seen: Arc<PageTable>,
    /// Pages have changed since the last search.
    search_again: bool,
    search_after: Option<std::time::Instant>,
}

impl Tab {
    pub fn new(session: Session, panel: Option<Panel>) -> Self {
        let diagram = session.is_diagram();
        let pdf = session.is_pdf();
        Self {
            diagram: diagram.then(Box::default),
            view: PageView::for_document(diagram),
            session,
            thumbnails: Thumbnails::default(),
            contents: Contents::default(),
            finder: Finder::default(),
            edit: EditMode::default(),
            panel: if !pdf && panel == Some(Panel::Files) { Some(Panel::Pages) } else { panel },
            password: String::new(),
            page_field: None,
            pages_active: false,
            close_when_saved: false,
            reveal_change: false,
            warned: false,
            suggested_name: "Новый документ".into(),
            seen: Arc::default(),
            search_again: false,
            search_after: None,
        }
    }

    pub fn name(&self, status: &Status) -> String {
        let name = status.path.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned());
        name.unwrap_or_else(|| self.suggested_name.clone())
    }

    pub fn title(&self, status: &Status) -> String {
        let name = self.name(status);
        if status.modified || self.diagram.as_ref().is_some_and(|d| d.has_changes()) {
            format!("{name} •")
        } else {
            name
        }
    }

    /// A text or a form field has been changed, but the document does not know it yet.
    pub fn has_typed(&self) -> bool {
        self.edit.has_changes()
            || self.view.fields.has_changes()
            || self.diagram.as_ref().is_some_and(|d| d.has_changes())
    }

    /// Gives what was typed so far to the document.
    pub fn finish_typing(&mut self) {
        if let Some(d) = &mut self.diagram {
            d.finish(&self.session);
        }
        self.edit.finish(&self.session);
        self.view.fields.finish(&self.session);
    }

    /// Where new pictures appear: the middle of what can be seen.
    pub fn middle(&self, status: &Status) -> (PageId, Option<Point>) {
        let center = self.view.center();
        let page = center.map_or(self.view.current_page(), |(page, _)| page);
        (status.pages.entries[page.min(status.pages.len() - 1)].id, center.map(|(_, at)| at))
    }

    /// Name that a dialog for writing a file starts with.
    pub fn suggestion(&self, status: &Status, suffix: &str) -> PathBuf {
        let path = status.path.clone().unwrap_or_else(|| PathBuf::from(&self.suggested_name));
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let ext = if self.session.is_docx() {
            "docx"
        } else if self.diagram.is_some() {
            "vsdx"
        } else {
            "pdf"
        };
        path.with_file_name(format!("{stem}{suffix}.{ext}"))
    }

    /// Adapts selection, search and scroll position when the list of pages has changed.
    pub fn follow_changes(&mut self, status: &Status, ctx: &egui::Context) {
        // Not after every letter that is typed.
        if self.search_again && !self.edit.is_typing() {
            if let Some(wait) = self.search_after.and_then(|t| t.checked_duration_since(std::time::Instant::now())) {
                ctx.request_repaint_after(wait);
            } else {
                self.search_again = false;
                self.search_after = None;
                self.repeat_search();
            }
        }
        if Arc::ptr_eq(&self.seen, &status.pages) {
            return;
        }
        let old = std::mem::replace(&mut self.seen, status.pages.clone());
        let same = |i: usize| match (old.entries.get(i), self.seen.entries.get(i)) {
            (Some(a), Some(b)) => a.id == b.id && a.key == b.key,
            (None, None) => true,
            _ => false,
        };
        // Measuring and saving publish the same pages again.
        let Some(changed) = (0..old.len().max(self.seen.len())).find(|&i| !same(i)) else { return };
        self.view.update_pages(status);
        self.thumbnails.update(&self.seen);
        if std::mem::take(&mut self.reveal_change) && !self.view.visible_pages().contains(&changed) {
            self.view.go_to(changed.min(self.seen.len().saturating_sub(1)), 0.0);
        }
        let moved = |place: Place| {
            let page = self.seen.index_of_id(old.entries.get(place.page)?.id)?;
            Some(Place { page, ..place })
        };
        self.finder.current = self.finder.current.and_then(moved);
        self.search_again = true;
        if self.edit.flowing() && self.finder.search.is_some() {
            let delay = std::time::Duration::from_millis(220);
            self.search_after = Some(std::time::Instant::now() + delay);
            ctx.request_repaint_after(delay);
        }
    }

    /// Searches the changed document for the same text, without jumping anywhere.
    fn repeat_search(&mut self) {
        if let Some(search) = &self.finder.search {
            search.stop();
            let query = search.query.clone();
            self.finder.search = Some(self.session.search(query, self.view.current_page()));
        }
    }
}

/// Selects the whole text of a field that just got the focus.
pub fn select_all_text(ui: &Ui, field: &egui::Response, length: usize) {
    if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), field.id) {
        let range = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(length));
        state.cursor.set_char_range(Some(range));
        state.store(ui.ctx(), field.id);
    }
}

impl Tab {
    /// `wide`: there is room for a long field.
    pub fn search_field(&mut self, ui: &mut Ui, focus: bool, wide: bool) {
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
        let field =
            ui.add(
                theme::field(&mut finder.text, "Найти (Ctrl+F)")
                    .id(egui::Id::unique("search"))
                    .desired_width(if wide { 190.0 } else { 110.0 }),
            );
        if focus || field.gained_focus() {
            finder.origin = None;
        }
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
        self.search_again = false;
        self.search_after = None;
        let finder = &mut self.finder;
        if let Some(old) = finder.search.take() {
            old.stop();
        }
        finder.current = None;
        // One letter matches almost everything; wait for the second one.
        let query = Query::new(&finder.text).filter(|_| finder.text.trim().chars().count() > 1);
        if let Some(query) = query {
            let here = self.view.destination();
            let from = match finder.origin {
                Some((page, place)) if place == here => page,
                _ => self.view.current_page(),
            };
            finder.origin = Some((from, here));
            finder.search = Some(self.session.search(query, from));
            finder.jump = true;
            if self.panel.is_some() {
                self.panel = Some(Panel::Search);
            }
        }
    }

    /// Jumps to the closest result once it is known.
    pub fn follow_search(&mut self) {
        let before = self.view.destination();
        if let (true, Some(search)) = (self.finder.jump, self.finder.search.clone()) {
            if let Some(place) = search.nearest() {
                self.finder.current = Some(place);
                self.finder.jump = false;
                self.finder.scroll_list = true;
                self.show_hit();
            } else if search.is_finished() {
                self.finder.jump = false;
            }
        }
        if self.finder.reveal {
            self.reveal_hit();
        }
        if let Some((_, place)) = &mut self.finder.origin
            && *place == before
        {
            *place = self.view.destination();
        }
    }

    pub fn step_hit(&mut self, forward: bool) {
        self.finder.origin = None;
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
    pub fn show_hit(&mut self) {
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
        let quads = search.locations(key, &details.text);
        self.finder.reveal = false;
        if let Some(quad) = quads.get(place.number).and_then(|q| q.first()) {
            self.view.reveal(place.page, &quad.bounds());
        }
    }
}

impl Finder {
    /// Position of the current result in the list.
    pub fn position(&self) -> Option<usize> {
        Some(self.search.as_ref()?.position(self.current?))
    }

    /// Coloured marks for results on a page.
    pub fn highlights(&self, session: &Session, page: usize, key: PageKey) -> Vec<(Quad, Color32)> {
        let Some(search) = &self.search else { return Vec::new() };
        if search.key(Place { page, number: 0 }) != Some(key) {
            return Vec::new();
        }
        let Some(details) = session.page_details(key) else { return Vec::new() };
        let mut marks = Vec::new();
        let cached = session.is_diagram().then(|| search.locations(key, &details.text));
        let located;
        let locations = match &cached {
            Some(quads) => quads.as_slice(),
            None => {
                located = search.query.locate(&details.text);
                located.as_slice()
            }
        };
        for (number, quads) in locations.iter().enumerate() {
            let color = if self.current == Some(Place { page, number }) {
                Color32::from_rgba_unmultiplied(0xFF, 0x8A, 0x00, 130)
            } else {
                Color32::from_rgba_unmultiplied(0xFF, 0xD6, 0x00, 100)
            };
            marks.extend(quads.iter().map(|&q| (q, color)));
        }
        marks
    }
}
