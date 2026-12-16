//! The main area: pages in a column, scrolling, zooming, text selection and links.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, pos2, vec2,
};
use kokodoc_engine::pages::{PageId, PageKey, PageTable};
use kokodoc_engine::pdf::{Point, Quad};
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::session::{PageLink, Session, Status};

use crate::commands::UiCommand;
use crate::edit::EditMode;
use crate::fields::{Fields, ShownPage};
use crate::layout::{Column, GAP};
use crate::pagemenu::{self, Editing, Under};
use crate::scroll::{Axis, BAR};
use crate::selection::{self, Caret, Selection};
use crate::theme;
use crate::tiles::{Spot, TileCache};

/// Screen units per point at 100 %.
pub const FULL_SIZE: f32 = 96.0 / 72.0;
const MIN_ZOOM: f32 = 0.05 * FULL_SIZE;
const MAX_ZOOM: f32 = 64.0 * FULL_SIZE;
/// Sharp pictures are requested when the zoom has not changed for this long.
const SETTLE: f64 = 0.09;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoomMode {
    /// The page fills the width of the window, but is not enlarged beyond a comfortable size.
    Initial,
    FitWidth,
    FitPage,
    Custom,
}

/// What the view wants from the application after a frame.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewAction {
    OpenUrl(String),
    /// A paper clip was clicked: page, position of the note on it and name of the file.
    SaveFile(PageId, usize, String),
    /// The user pressed the mouse button in the view: keys belong to it from now on.
    Pressed,
    /// Something was chosen in the menu of the right button.
    Command(UiCommand),
}

pub struct PageView {
    pub mode: ZoomMode,
    /// Screen units per point.
    zoom: f32,
    min_zoom: f32,
    x: Axis,
    y: Axis,
    pages: Arc<PageTable>,
    column: Column,
    revision: u64,
    area: Rect,
    pixels_per_point: f32,
    /// Zoom used for sharp pictures, and since when the current zoom is in force.
    sharp_zoom: f32,
    zoom_since: f64,
    selection: Option<Selection>,
    /// Form fields on the pages.
    pub fields: Fields,
    /// What the menu is about.
    under: Under,
    /// Last scrolling direction: pages ahead are prepared first.
    forward: bool,
}

impl Default for PageView {
    fn default() -> Self {
        Self {
            mode: ZoomMode::Initial,
            zoom: FULL_SIZE,
            min_zoom: MIN_ZOOM,
            x: Axis::default(),
            y: Axis::default(),
            pages: Arc::default(),
            column: Column::default(),
            revision: u64::MAX,
            area: Rect::NOTHING,
            pixels_per_point: 1.0,
            sharp_zoom: 0.0,
            zoom_since: 0.0,
            selection: None,
            fields: Fields::default(),
            under: Under::default(),
            forward: true,
        }
    }
}

fn to_screen(page: Rect, zoom: f32, p: Point) -> Pos2 {
    page.min + vec2(p.x, p.y) * zoom
}

/// Filled shape over a part of a page.
pub fn quad_shape(page: Rect, zoom: f32, quad: &Quad, color: Color32) -> Shape {
    let points = quad.corners().map(|p| to_screen(page, zoom, p)).to_vec();
    Shape::convex_polygon(points, color, Stroke::NONE)
}

impl PageView {
    pub fn for_document(diagram: bool) -> Self {
        Self { min_zoom: if diagram { 0.0001 } else { MIN_ZOOM }, ..Self::default() }
    }
    pub fn set_mode(&mut self, mode: ZoomMode) {
        self.mode = mode;
        self.apply_zoom_mode();
    }

    /// Screen units per point.
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Pages that are on screen in this frame.
    pub fn drawn_pages(&self) -> std::ops::Range<usize> {
        self.column.visible(self.y.offset, self.y.offset + f64::from(self.area.height().max(0.0)), self.zoom)
    }

    /// Page and position on it under files that are dropped onto the view.
    pub fn locate_drop(&self, at: Pos2) -> Option<(usize, Point)> {
        self.locate(at).filter(|(page, _)| self.area.contains(at) && self.page_rect(*page).contains(at))
    }

    /// The page in the middle of the view and the middle of its visible part: where new things appear.
    pub fn center(&self) -> Option<(usize, Point)> {
        let (page, _) = self.locate(self.area.center())?;
        let part = self.page_rect(page).intersect(self.area);
        self.locate(part.center()).filter(|(p, _)| *p == page)
    }

    pub fn percent(&self) -> f32 {
        self.zoom / FULL_SIZE * 100.0
    }

    pub fn set_percent(&mut self, percent: f32) {
        self.mode = ZoomMode::Custom;
        self.zoom_at(percent / 100.0 * FULL_SIZE, self.area.center());
    }

    /// Zooms to the next round value.
    pub fn zoom_step(&mut self, closer: bool) {
        const STEPS: &[f32] = &[
            5.0, 8.0, 12.5, 25.0, 33.0, 50.0, 67.0, 75.0, 90.0, 100.0, 110.0, 125.0, 150.0, 175.0, 200.0, 250.0, 300.0,
            400.0, 500.0, 600.0, 800.0, 1200.0, 1600.0, 2400.0, 3200.0, 4800.0, 6400.0,
        ];
        let now = self.percent();
        if self.min_zoom < MIN_ZOOM && ((!closer && now <= 5.01) || (closer && now < 3.)) {
            self.set_percent(if closer { now * 1.6 } else { now / 1.6 });
            return;
        }
        let next = if closer {
            STEPS.iter().find(|&&s| s > now * 1.01)
        } else {
            STEPS.iter().rev().find(|&&s| s < now * 0.99)
        };
        if let Some(&next) = next {
            self.set_percent(next);
        }
    }

    /// The page in the upper part of the view.
    pub fn current_page(&self) -> usize {
        let y = self.y.destination() + f64::from(self.area.height().max(0.0)) / 3.0;
        self.column.page_at(y, self.zoom)
    }

    /// How far down the view is or is going to be; only for finding out whether it has been moved.
    pub fn destination(&self) -> f64 {
        self.y.destination()
    }

    /// All pages that can be seen, at least partly, when a running animation has ended.
    pub fn visible_pages(&self) -> std::ops::Range<usize> {
        let top = self.y.destination();
        self.column.visible(top, top + f64::from(self.area.height().max(0.0)), self.zoom)
    }

    /// Scrolls to a page; `offset` is the distance from its top in points.
    pub fn go_to(&mut self, page: usize, offset: f32) {
        let top = self.column.top(page.min(self.column.len().saturating_sub(1)), self.zoom);
        let target = (top - GAP / 2.0 + f64::from(offset * self.zoom)).max(0.0);
        // Nearby places are approached smoothly, distant ones at once.
        if (target - self.y.offset).abs() < f64::from(self.area.height()) * 2.5 {
            self.y.glide(target);
        } else {
            self.y.jump(target);
        }
    }

    /// Makes a part of a page visible without moving more than necessary.
    pub fn reveal(&mut self, page: usize, area: &kokodoc_engine::pdf::Rect) {
        let top = self.column.top(page, self.zoom);
        let (y0, y1) = (top + f64::from(area.y0 * self.zoom), top + f64::from(area.y1 * self.zoom));
        let (view, height) = (self.y.destination(), f64::from(self.area.height()));
        if y0 < view + 40.0 || y1 > view + height - 40.0 {
            let target = ((y0 + y1 - height) / 2.0).max(0.0);
            if (target - self.y.offset).abs() < height * 2.5 { self.y.glide(target) } else { self.y.jump(target) }
        }
        if let Some(entry) = self.pages.entries.get(page) {
            let left = f64::from(self.page_left(entry.width)) + self.x.offset;
            let (x0, x1) = (left + f64::from(area.x0 * self.zoom), left + f64::from(area.x1 * self.zoom));
            let width = f64::from(self.area.width());
            if x0 < self.x.offset || x1 > self.x.offset + width {
                self.x.jump(((x0 + x1 - width) / 2.0).max(0.0));
            }
        }
    }

    fn content_width(&self) -> f64 {
        f64::from(self.column.width * self.zoom) + 2.0 * GAP
    }

    /// Left edge of a page relative to the view.
    fn page_left(&self, width: f32) -> f32 {
        let content = self.content_width().max(f64::from(self.area.width()));
        ((content - f64::from(width * self.zoom)) / 2.0 - self.x.offset) as f32
    }

    /// Page rectangle on screen, aligned to physical pixels so that pictures stay sharp.
    pub fn page_rect(&self, page: usize) -> Rect {
        let entry = &self.pages.entries[page];
        let left = self.area.left() + self.page_left(entry.width);
        let top = f64::from(self.area.top()) + self.column.top(page, self.zoom) - self.y.offset;
        let ppp = f64::from(self.pixels_per_point);
        let align = |v: f64| ((v * ppp).round() / ppp) as f32;
        Rect::from_min_size(pos2(align(f64::from(left)), align(top)), vec2(entry.width, entry.height) * self.zoom)
    }

    /// Page and position on it (in points) for a place on screen.
    pub fn locate(&self, at: Pos2) -> Option<(usize, Point)> {
        if self.column.is_empty() {
            return None;
        }
        let y = self.y.offset + f64::from(at.y - self.area.top());
        let page = self.column.page_at(y, self.zoom);
        let local = (at - self.page_rect(page).min) / self.zoom;
        Some((page, Point::new(local.x, local.y)))
    }

    /// A place on screen in the coordinates of a page, even if it is outside of this page.
    pub fn locate_on(&self, page: usize, at: Pos2) -> Point {
        let local = (at - self.page_rect(page).min) / self.zoom;
        Point::new(local.x, local.y)
    }

    fn zoom_at(&mut self, zoom: f32, anchor: Pos2) {
        let zoom = zoom.clamp(self.min_zoom, MAX_ZOOM);
        if zoom == self.zoom || self.column.is_empty() {
            self.zoom = zoom;
            return;
        }
        let local = anchor - self.area.min;
        let y = self.y.offset + f64::from(local.y);
        let page = self.column.page_at(y, self.zoom);
        let (width, height) = (self.pages.entries[page].width, f64::from(self.pages.entries[page].height));
        let (old, new) = (f64::from(self.zoom), f64::from(zoom));
        // Pages grow, the gaps between them do not.
        let down = y - self.column.top(page, self.zoom);
        let on_page = down.clamp(0.0, height * old);
        let down = on_page / old * new + (down - on_page);
        let right = f64::from(local.x - self.page_left(width)) / old;
        self.zoom = zoom;
        self.y.jump(self.column.top(page, zoom) + down - f64::from(local.y));
        self.x.jump(0.0);
        let left = f64::from(self.page_left(width));
        self.x.jump((left + right * new - f64::from(local.x)).max(0.0));
        self.clamp();
    }

    fn clamp(&mut self) {
        self.x.offset = self.x.offset.clamp(0.0, Axis::max(self.content_width(), self.area.width()));
        self.y.offset = self.y.offset.clamp(0.0, Axis::max(self.column.height(self.zoom), self.area.height()));
    }

    fn apply_zoom_mode(&mut self) {
        if !self.area.is_positive() {
            return; // not shown yet
        }
        let page = self.current_page();
        let Some(entry) = self.pages.entries.get(page) else { return };
        let free = self.area.size() - vec2(2.0 * GAP as f32 + BAR, 2.0 * GAP as f32);
        let by_width = free.x / entry.width;
        let zoom = match self.mode {
            ZoomMode::Initial => by_width.min(1.35 * FULL_SIZE),
            ZoomMode::FitWidth => by_width,
            ZoomMode::FitPage => by_width.min(free.y / entry.height),
            ZoomMode::Custom => return,
        };
        if (zoom - self.zoom).abs() > 1e-4 {
            let anchor = self.area.center_top();
            self.zoom_at(zoom, anchor);
        }
    }

    /// Takes over a changed page list, keeping the page at the top of the view in place.
    pub fn update_pages(&mut self, status: &Status) {
        if self.revision == status.revision {
            return;
        }
        let top = (!self.column.is_empty()).then(|| {
            // The first page that can be seen. At the edge there may be just a gap: the page above it is out of sight.
            let page = self.column.page_at(self.y.offset + GAP, self.zoom);
            (page, self.pages.entries[page].id, self.y.offset - self.column.top(page, self.zoom))
        });
        let old = std::mem::replace(&mut self.pages, status.pages.clone());
        self.column = Column::new(&self.pages);
        self.revision = status.revision;
        if let Some((page, id, offset)) = top {
            let same = self.pages.entries.get(page).is_some_and(|e| e.id == id);
            let page = if same { page } else { self.pages.index_of_id(id).unwrap_or(page) };
            let destination = self.y.destination() - self.y.offset;
            self.y.jump(self.column.top(page.min(self.column.len().saturating_sub(1)), self.zoom) + offset);
            if destination != 0.0 {
                self.y.glide(self.y.offset + destination);
            }
        }
        // Measuring pages does not change their contents; any other change may move the text.
        let same_pages =
            old.len() == self.pages.len() && old.entries.iter().zip(&self.pages.entries).all(|(a, b)| a.key == b.key);
        if !same_pages {
            self.selection = None;
            // A turned page should fit the window again.
            self.apply_zoom_mode();
        }
    }

    pub fn selection(&self) -> Option<Selection> {
        self.selection.filter(|s| !s.is_empty())
    }

    pub fn select_all(&mut self) {
        if !self.column.is_empty() {
            let end = Caret { page: self.column.len() - 1, index: usize::MAX };
            self.selection = Some(Selection { anchor: Caret { page: 0, index: 0 }, head: end });
        }
    }

    /// Draws the view and handles input. Returns the pictures that are missing, most important first.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        session: &Session,
        status: &Status,
        renderer: &Renderer,
        cache: &mut TileCache,
        highlights: &dyn Fn(usize, PageKey) -> Vec<(Quad, Color32)>,
        mut edit: Option<&mut EditMode>,
        mut diagram: Option<&mut crate::diagram::DiagramEdit>,
        actions: &mut Vec<ViewAction>,
    ) -> Vec<TileId> {
        let area = ui.available_rect_before_wrap();
        let resized = area.size() != self.area.size();
        // A bar that appears above the pages covers them instead of pushing them down.
        if self.area.is_positive() && self.y.offset > 0.0 {
            self.y.shift(f64::from(area.top() - self.area.top()));
        }
        self.area = area;
        self.pixels_per_point = ui.ctx().pixels_per_point();
        let first_time = self.column.is_empty();
        self.update_pages(status);
        if self.column.is_empty() {
            return Vec::new();
        }
        if resized || first_time {
            self.apply_zoom_mode();
        }

        let response = ui.allocate_rect(area, Sense::click_and_drag());
        if response.contains_pointer() && ui.input(|i| i.pointer.any_pressed()) {
            actions.push(ViewAction::Pressed);
        }
        if let Some(edit) = &mut edit {
            self.selection = None;
            edit.keyboard(ui, session);
            if edit.flowing() {
                edit.word_cursor(ui, &response, self, session, status);
            }
        }
        if let Some(d) = &mut diagram {
            self.selection = None;
            d.keyboard(ui, session, status);
        }
        self.keyboard(ui);
        self.wheel(ui, &response);
        let before = self.y.offset;
        self.y.advance(ui, self.column.height(self.zoom), area.height());
        self.x.advance(ui, self.content_width(), area.width());
        if self.y.offset != before {
            self.forward = self.y.offset > before;
        }

        let painter = ui.painter_at(area);
        let visible = self.column.visible(self.y.offset, self.y.offset + f64::from(area.height()), self.zoom);
        self.paint_desk(&painter, visible.clone(), theme::desk(ui));

        // While the zoom changes, old pictures are stretched; drawing every step would be wasted work.
        let now = ui.input(|i| i.time);
        if self.sharp_zoom == 0.0 {
            self.sharp_zoom = self.zoom;
        } else if self.sharp_zoom != self.zoom {
            if self.zoom_since == 0.0 {
                self.zoom_since = now;
            }
            if now - self.zoom_since >= SETTLE && !self.zooming(ui) {
                self.sharp_zoom = self.zoom;
                self.zoom_since = 0.0;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
            }
        }
        let scale = self.sharp_zoom * self.pixels_per_point;

        // Before anything is painted, so that a thing and its frame move together with the pointer.
        if let Some(edit) = &mut edit {
            edit.follow_pointer(ui, &response, self, session, status);
        }
        let mut lifts = edit.as_ref().map(|edit| edit.lifts()).unwrap_or_default();
        if let Some(d) = &mut diagram {
            d.pointer(ui, &response, self, session, status);
            lifts.extend(d.lift(status));
        }

        let mut wanted = Vec::new();
        let border = ui.visuals().widgets.noninteractive.bg_stroke;
        for page in visible.clone() {
            let entry = self.pages.entries[page];
            let rect = self.page_rect(page);
            let part = rect.intersect(area);
            let in_pixels = |p: Pos2| ((p - rect.min) / self.zoom * scale).to_pos2();
            let part = Rect::from_min_max(in_pixels(part.min), in_pixels(part.max));
            let needed = cache.needed(session.id(), renderer, &entry, scale, part, &lifts);
            let is_sharp = needed.iter().all(|(_, missing)| !missing) && self.sharp_zoom == self.zoom;
            if is_sharp {
                cache.drop_outdated(&entry, scale);
                cache.is_complete(&entry, Spot::Main);
            }
            let clipped = painter.with_clip_rect(rect.intersect(area));
            cache.paint(&clipped, &entry, rect, scale, Spot::Main, is_sharp, &lifts);
            painter.rect_stroke(rect, 0.0, border, StrokeKind::Outside);
            if !cache.has_page(&entry) {
                self.placeholder(&painter, renderer, page, entry.key, rect);
            }
            wanted.extend(needed.into_iter().filter(|(_, missing)| *missing).map(|(id, _)| id));
        }
        self.decorate(&painter, session, visible.clone(), highlights);
        let mut editing = Editing::No;
        if let Some(d) = diagram {
            d.show(ui, &response, &painter, self, session, status, cache, actions);
        } else {
            match edit {
                Some(edit) => {
                    edit.show(ui, &painter, &response, self, session, status);
                    editing = edit.under();
                }
                None => {
                    let page = |page: usize| {
                        let entry = &self.pages.entries[page];
                        ShownPage { id: entry.id, key: entry.key, rect: self.page_rect(page) }
                    };
                    let pages: Vec<ShownPage> = visible.clone().map(page).collect();
                    let outcome = self.fields.show(ui, &painter, &response, &pages, self.zoom, session, cache.paper);
                    if let Some((page, area)) = outcome.reveal
                        && let Some(page) = self.pages.index_of_id(page)
                    {
                        self.reveal(page, &area);
                    }
                    if !outcome.pointer_taken {
                        self.pointer(ui, &response, session, actions);
                    }
                }
            }

            if status.busy.is_none() {
                self.menu(&response, session, editing, actions);
            }
        }

        let label = self.y.is_dragged().then(|| format!("{} / {}", self.current_page() + 1, self.column.len()));
        let id = response.id;
        self.y.bar(ui, id.with("vertical"), area, self.column.height(self.zoom), true, label);
        self.x.bar(ui, id.with("horizontal"), area, self.content_width(), false, None);

        // Prepare pages that will probably be needed next.
        let (ahead, behind) = if self.forward { (3, 1) } else { (1, 3) };
        let after = (visible.end..(visible.end + ahead).min(self.column.len())).collect::<Vec<_>>();
        let earlier = (visible.start.saturating_sub(behind)..visible.start).rev().collect::<Vec<_>>();
        let order = if self.forward { [after, earlier] } else { [earlier, after] };
        for page in order.concat() {
            let entry = self.pages.entries[page];
            let edge = if page >= visible.end { 0.0 } else { (entry.height * scale - area.height()).max(0.0) };
            let size = area.size() * self.pixels_per_point;
            let left = ((entry.width * scale - size.x) / 2.0).max(0.0);
            let part = Rect::from_min_size(pos2(left, edge), size);
            let needed = cache.needed(session.id(), renderer, &entry, scale, part, &[]);
            wanted.extend(needed.into_iter().filter(|(_, missing)| *missing).map(|(id, _)| id));
        }
        wanted
    }

    /// The menu of the right button.
    fn menu(&mut self, response: &Response, session: &Session, editing: Editing, actions: &mut Vec<ViewAction>) {
        if response.secondary_clicked() {
            self.under = Under { editing, pdf: session.is_pdf(), word: session.is_docx(), ..Under::default() };
            let at = response.interact_pointer_pos().or(response.hover_pos());
            let on_page = at.and_then(|at| Some((at, self.locate(at)?)));
            if let Some((_, (page, p))) = on_page.filter(|(at, (page, _))| self.page_rect(*page).contains(*at)) {
                let entry = &self.pages.entries[page];
                self.under.place = Some((entry.id, p));
                // The page before the change that is going on: its text is known already.
                let key = entry.layers.map_or(entry.key, |layers| layers.original);
                if let Some(details) = session.page_details(key) {
                    self.under.text = selection::char_under(&details.text, p).is_some();
                    self.under.link = details.links.iter().find(|l| l.rect.contains(p)).cloned();
                    let file = details.files.iter().find(|f| f.rect.contains(p));
                    self.under.file = file.map(|f| (f.index, f.name.clone()));
                }
            }
        }
        let marked = self.selection.is_some_and(|s| !s.is_empty());
        let number = self.under.place.and_then(|(id, _)| self.pages.index_of_id(id)).map(|i| i + 1);
        let under = &self.under;
        response.context_menu(|ui| {
            if let Some(command) = pagemenu::show(ui, under, marked, number) {
                actions.push(ViewAction::Command(command));
                ui.close();
            }
        });
    }

    /// Goes where a link inside the document leads. `None`: it leads out of the document.
    pub fn follow(&mut self, link: &PageLink) -> Option<()> {
        let (target, y) = link.target?;
        if let Some(page) = self.pages.index_of_id(target) {
            self.go_to(page, if y.is_finite() { y } else { 0.0 });
        }
        Some(())
    }

    /// Fills what the pages leave free.
    fn paint_desk(&self, painter: &egui::Painter, visible: std::ops::Range<usize>, color: Color32) {
        let area = self.area;
        let mut y = area.top();
        let fill = |x0: f32, x1: f32, y0: f32, y1: f32| {
            if x1 > x0 && y1 > y0 {
                painter.rect_filled(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)), 0.0, color);
            }
        };
        for page in visible {
            // A little goes below the edges of the page, which are not always at whole pixels.
            let page = self.page_rect(page).shrink(1.5);
            let bottom = page.bottom().min(area.bottom());
            fill(area.left(), area.right(), y, page.top());
            let top = page.top().max(area.top());
            fill(area.left(), page.left(), top, bottom);
            fill(page.right(), area.right(), top, bottom);
            y = bottom.max(y);
        }
        fill(area.left(), area.right(), y, area.bottom());
    }

    fn zooming(&self, ui: &Ui) -> bool {
        ui.input(|i| i.zoom_delta() != 1.0)
    }

    fn placeholder(&self, painter: &egui::Painter, renderer: &Renderer, page: usize, key: PageKey, rect: Rect) {
        let center = rect.intersect(self.area).center();
        let gray = Color32::from_gray(170);
        match renderer.failure(key) {
            Some(reason) => {
                painter.text(
                    center - vec2(0.0, 26.0),
                    Align2::CENTER_CENTER,
                    theme::icon::WARNING,
                    theme::icon_font(28.0),
                    gray,
                );
                painter.text(
                    center,
                    Align2::CENTER_TOP,
                    "Страницу не удалось прочитать",
                    FontId::proportional(15.0),
                    gray,
                );
                painter.text(center + vec2(0.0, 22.0), Align2::CENTER_TOP, reason, FontId::proportional(11.0), gray);
            }
            None => {
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    page + 1,
                    FontId::proportional(28.0),
                    Color32::from_gray(215),
                );
            }
        }
    }

    /// Search results and the selection.
    fn decorate(
        &self,
        painter: &egui::Painter,
        session: &Session,
        visible: std::ops::Range<usize>,
        highlights: &dyn Fn(usize, PageKey) -> Vec<(Quad, Color32)>,
    ) {
        for page in visible {
            let key = self.pages.entries[page].key;
            let rect = self.page_rect(page);
            for (quad, color) in highlights(page, key) {
                painter.add(quad_shape(rect, self.zoom, &quad, color));
            }
            let Some(selection) = self.selection() else { continue };
            if page < selection.first().page || page > selection.last().page {
                continue;
            }
            if let Some(details) = session.page_details(key) {
                let range = selection.on_page(page, details.text.chars.len());
                for quad in selection::range_quads(&details.text, range) {
                    painter.add(quad_shape(
                        rect,
                        self.zoom,
                        &quad,
                        Color32::from_rgba_unmultiplied(0x2F, 0x6F, 0xDE, 80),
                    ));
                }
            }
        }
    }

    pub(crate) fn scroll_drag(&mut self, ui: &Ui, at: Pos2) {
        let overshoot = (at.y - self.area.bottom()).max(0.0) - (self.area.top() - at.y).max(0.0);
        if overshoot != 0.0 {
            self.y.scroll_by(f64::from(overshoot.clamp(-60.0, 60.0)) * 0.4);
            ui.ctx().request_repaint();
        }
    }

    pub(crate) fn text_start(&self) -> Point {
        let page = self.current_page();
        if page >= self.pages.len() {
            return Point::default();
        }
        let p = self.locate_on(page, self.area.left_top());
        Point::new(p.x.max(0.), p.y.max(0.))
    }

    fn keyboard(&mut self, ui: &Ui) {
        // Keys belong to a focused text field, if there is one.
        if ui.memory(|m| m.focused().is_some()) {
            return;
        }
        let page = f64::from(self.area.height()) * 0.9;
        let end = self.column.height(self.zoom);
        let from = self.y.destination();
        let pressed = |modifiers: Modifiers, key: Key| ui.input_mut(|i| i.consume_key(modifiers, key));
        let target = if pressed(Modifiers::NONE, Key::PageDown) || pressed(Modifiers::NONE, Key::Space) {
            from + page
        } else if pressed(Modifiers::NONE, Key::PageUp) || pressed(Modifiers::SHIFT, Key::Space) {
            from - page
        } else if pressed(Modifiers::NONE, Key::ArrowDown) {
            from + 60.0
        } else if pressed(Modifiers::NONE, Key::ArrowUp) {
            from - 60.0
        } else if pressed(Modifiers::NONE, Key::ArrowRight) {
            return self.go_to((self.current_page() + 1).min(self.column.len() - 1), 0.0);
        } else if pressed(Modifiers::NONE, Key::ArrowLeft) {
            return self.go_to(self.current_page().saturating_sub(1), 0.0);
        } else if pressed(Modifiers::NONE, Key::Home) {
            return self.y.jump(0.0);
        } else if pressed(Modifiers::NONE, Key::End) {
            return self.y.jump(end);
        } else {
            return;
        };
        self.y.glide(target.clamp(0.0, Axis::max(end, self.area.height())));
    }

    fn wheel(&mut self, ui: &Ui, response: &Response) {
        // Not hovered(): that would be false while the scroll bar or a page object is under the pointer.
        if !response.contains_pointer() {
            return;
        }
        let (zoom, delta, pointer) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta(), i.pointer.hover_pos()));
        if zoom != 1.0 {
            self.mode = ZoomMode::Custom;
            self.zoom_at(self.zoom * zoom, pointer.unwrap_or(self.area.center()));
            self.zoom_since = ui.input(|i| i.time);
        } else {
            self.y.scroll_by(-f64::from(delta.y));
            self.x.scroll_by(-f64::from(delta.x));
        }
        if response.dragged_by(PointerButton::Middle) {
            let drag = response.drag_delta();
            self.y.scroll_by(-f64::from(drag.y));
            self.x.scroll_by(-f64::from(drag.x));
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
    }

    /// Text selection and links.
    fn pointer(&mut self, ui: &Ui, response: &Response, session: &Session, actions: &mut Vec<ViewAction>) {
        let Some(at) = response.interact_pointer_pos().or(response.hover_pos()) else { return };
        let Some((page, point)) = self.locate(at) else { return };
        let Some(details) = session.page_details(self.pages.entries[page].key) else { return };
        let text = &details.text;

        if let Some(file) = details.files.iter().find(|f| f.rect.contains(point)) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            response.clone().on_hover_text_at_pointer(format!("{}\nЩёлкните, чтобы сохранить", file.name));
            if response.clicked() {
                actions.push(ViewAction::SaveFile(self.pages.entries[page].id, file.index, file.name.clone()));
            }
            return;
        }
        let link = details.links.iter().find(|l| l.rect.contains(point));
        let under = selection::char_under(text, point);
        if response.hovered() {
            if link.is_some() && !response.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            } else if under.is_some() || response.dragged_by(PointerButton::Primary) {
                ui.ctx().set_cursor_icon(CursorIcon::Text);
            }
        }

        let caret = Caret { page, index: selection::caret_at(text, point) };
        let pressed = ui.input(|i| i.pointer.primary_pressed()) && response.contains_pointer();
        if pressed && response.is_pointer_button_down_on() {
            let shift = ui.input(|i| i.modifiers.shift);
            match &mut self.selection {
                Some(selection) if shift => selection.head = caret,
                _ => self.selection = Some(Selection { anchor: caret, head: caret }),
            }
        } else if response.dragged_by(PointerButton::Primary) {
            if let Some(selection) = &mut self.selection {
                selection.head = caret;
            }
            // Dragging beyond the edge scrolls.
            self.scroll_drag(ui, at);
        }
        if let Some(index) = under.filter(|_| response.double_clicked() || response.triple_clicked()) {
            let range = if response.triple_clicked() {
                selection::line_at(text, index)
            } else {
                selection::word_at(text, index)
            };
            self.selection =
                Some(Selection { anchor: Caret { page, index: range.start }, head: Caret { page, index: range.end } });
        } else if response.clicked()
            && let Some(link) = link
            && self.follow(link).is_none()
            && !link.uri.is_empty()
        {
            actions.push(ViewAction::OpenUrl(link.uri.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokodoc_engine::pages::PageEntry;
    use kokodoc_engine::pdf::{DocInfo, PageInfo};
    use kokodoc_engine::session::Phase;

    fn status(entries: &[PageEntry], revision: u64) -> Status {
        Status {
            phase: Phase::Ready,
            path: None,
            info: DocInfo::default(),
            pages: Arc::new(PageTable { entries: entries.to_vec() }),
            outline: Arc::default(),
            files: Arc::default(),
            modified: false,
            needs_name: false,
            signed: false,
            undo: None,
            redo: None,
            busy: None,
            printing: None,
            revision,
        }
    }

    #[test]
    fn the_page_on_screen_stays_when_the_order_changes() {
        let page = |_| PageEntry::new(&PageInfo { width: 500.0, height: 700.0, ..Default::default() });
        let mut entries: Vec<PageEntry> = (0..9).map(page).collect();
        let mut view = PageView::default();
        view.update_pages(&status(&entries, 1));
        // Not only when a part of the page is above the edge, but also right after going to it.
        for down in [0.0, 300.0] {
            view.go_to(2, down);
            entries.reverse();
            view.update_pages(&status(&entries, view.revision + 1));
            let distance = view.column.top(6, view.zoom) - view.y.offset;
            assert!((distance - GAP / 2.0 + f64::from(down * view.zoom)).abs() < 1e-3, "{down}: {distance}");
            entries.reverse();
            view.update_pages(&status(&entries, view.revision + 1));
        }
    }
}
