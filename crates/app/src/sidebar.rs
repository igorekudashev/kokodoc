//! The panel on the left: page thumbnails, table of contents, search results, attached files.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, FontId, Key, Label, Modifiers, PointerButton, Pos2, Rect, Response, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::pages::{PageId, PageTable};
use kokodoc_engine::pdf::OutlineItem;
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::search::{MAX_HITS, Search};
use kokodoc_engine::session::{Session, Status};

use crate::commands::UiCommand;
use crate::messages;
use crate::scroll::Axis;
use crate::theme::{self, ACCENT, icon};
use crate::tiles::{Spot, TileCache};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Pages,
    Contents,
    Search,
    Files,
}

/// Page thumbnails in a grid that adapts to the width of the panel.
#[derive(Default)]
pub struct Thumbnails {
    y: Axis,
    /// Chosen pages. If there are none, commands concern the page in the main view.
    selected: HashSet<PageId>,
    /// Page from which Shift+click selects a range.
    anchor: Option<PageId>,
    /// Page that was current in the last frame: the panel follows the main view.
    followed: Option<usize>,
    /// Chosen pages are being dragged to another place.
    dragging: bool,
}

const CELL: f32 = 148.0;
const PICTURE: egui::Vec2 = vec2(116.0, 150.0);
const ROW: f32 = PICTURE.y + 34.0;
const TOP: f32 = 8.0;

/// What the panel needs to know about the rest of the window.
pub struct PanelView<'a> {
    pub session: &'a Session,
    pub status: &'a Status,
    pub renderer: &'a Renderer,
    /// The current page of the main view and all pages visible there.
    pub current: usize,
    pub visible: Range<usize>,
    /// The panel was clicked last: keys like Delete belong to it.
    pub active: bool,
    /// Files are being dragged over the window at this place.
    pub files_at: Option<Pos2>,
}

/// Geometry of the grid for one frame.
struct Grid {
    area: Rect,
    columns: usize,
    count: usize,
    cell: f32,
    offset: f64,
}

impl Grid {
    fn row_top(&self, row: usize) -> f32 {
        self.area.top() + TOP + (row as f64 * f64::from(ROW) - self.offset) as f32
    }

    fn cell(&self, index: usize) -> Rect {
        let (row, column) = (index / self.columns, index % self.columns);
        let min = pos2(self.area.left() + column as f32 * self.cell, self.row_top(row));
        Rect::from_min_size(min, vec2(self.cell, ROW))
    }

    fn page_at(&self, at: Pos2) -> Option<usize> {
        let down = f64::from(at.y - self.area.top() - TOP) + self.offset;
        let column = ((at.x - self.area.left()) / self.cell) as usize;
        let index = (down.max(0.0) / f64::from(ROW)) as usize * self.columns + column.min(self.columns - 1);
        (index < self.count).then_some(index)
    }

    /// The gap between pages closest to a place: the page behind it and the line that marks it.
    fn gap_at(&self, at: Pos2) -> (usize, Rect) {
        let down = ((f64::from(at.y - self.area.top() - TOP) + self.offset) / f64::from(ROW)).max(0.0);
        if self.columns == 1 {
            let index = (down.round() as usize).min(self.count);
            let y = self.row_top(index) - 5.0;
            return (index, Rect::from_x_y_ranges(self.area.x_range().shrink(10.0), y - 1.5..=y + 1.5));
        }
        let row = (down as usize).min(self.count.saturating_sub(1) / self.columns);
        let column = (((at.x - self.area.left()) / self.cell).round().max(0.0) as usize).min(self.columns);
        let index = (row * self.columns + column).min(self.count);
        let x = self.area.left() + (index - row * self.columns) as f32 * self.cell;
        let x = x.clamp(self.area.left() + 3.0, self.area.right() - 3.0);
        let top = self.row_top(row);
        (index, Rect::from_x_y_ranges(x - 1.5..=x + 1.5, top..=top + PICTURE.y))
    }
}

impl Thumbnails {
    /// The pages that commands concern, in the order of the document.
    pub fn chosen(&self, pages: &PageTable, current: usize) -> Vec<PageId> {
        let ids = pages.entries.iter().map(|e| e.id);
        if self.selected.is_empty() {
            ids.skip(current).take(1).collect()
        } else {
            ids.filter(|id| self.selected.contains(id)).collect()
        }
    }

    pub fn select(&mut self, pages: impl IntoIterator<Item = PageId>) {
        self.selected = pages.into_iter().collect();
        self.anchor = None;
    }

    /// Takes over a changed list of pages.
    pub fn update(&mut self, pages: &PageTable) {
        let known = pages.positions();
        self.selected.retain(|id| known.contains_key(id));
        // The same number can mean another page now.
        self.followed = None;
    }

    /// Returns missing pictures and the page that was clicked.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        view: &PanelView,
        cache: &mut TileCache,
        commands: &mut Vec<UiCommand>,
    ) -> (Vec<TileId>, Option<usize>) {
        let diagram = view.session.is_diagram();
        if !diagram {
            self.tools(ui, view, commands);
        }
        let area = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(area, Sense::click_and_drag());
        let pages: &Arc<PageTable> = &view.status.pages;
        let columns = ((area.width() / CELL).floor() as usize).max(1);
        let rows = pages.len().div_ceil(columns);
        let height = rows as f64 * f64::from(ROW) + f64::from(TOP);
        if response.contains_pointer() {
            let delta = ui.input(|i| i.smooth_scroll_delta().y);
            self.y.scroll_by(-f64::from(delta));
        }
        self.follow(view, columns, area.height());
        self.y.advance(ui, height, area.height());

        let grid =
            Grid { area, columns, count: pages.len(), cell: area.width() / columns as f32, offset: self.y.offset };
        let pointer = response.hover_pos();
        let hovered = pointer.and_then(|p| grid.page_at(p)).filter(|_| !self.dragging);
        let mut clicked = None;
        if response.secondary_clicked()
            && let Some(page) = hovered
            && !self.selected.contains(&pages.entries[page].id)
        {
            self.select([pages.entries[page].id]);
            clicked = Some(page);
        }
        if response.clicked()
            && let Some(page) = hovered
        {
            self.click(ui, pages, page);
            clicked = Some(page);
        }

        let first = (self.y.offset / f64::from(ROW)) as usize;
        let last = ((self.y.offset + f64::from(area.height())) / f64::from(ROW)) as usize;
        let mut wanted = Vec::new();
        for page in (first * columns..(last + 1) * columns).take_while(|&p| p < pages.len()) {
            let cell = grid.cell(page);
            let missing = self.page(ui, view, cache, page, area, cell, hovered == Some(page));
            wanted.extend(missing);
        }
        if !diagram {
            self.drag(ui, &response, &grid, pages, commands);
        }
        if let Some(at) = view.files_at.filter(|at| area.contains(*at)) {
            ui.painter_at(area).rect_filled(grid.gap_at(at).1, 1.5, ACCENT);
        }
        let label = self.y.is_dragged().then(|| format!("{}", first * columns + 1));
        self.y.bar(ui, response.id.with("bar"), area, height, true, label);
        if !diagram {
            response.context_menu(|ui| self.menu(ui, view, commands));
        }
        (wanted, clicked)
    }

    /// Position in front of which files are inserted when they are dropped at a place.
    pub fn drop_position(&self, area: Rect, at: Pos2, count: usize) -> Option<usize> {
        if !area.contains(at) {
            return None;
        }
        let columns = ((area.width() / CELL).floor() as usize).max(1);
        let grid = Grid { area, columns, count, cell: area.width() / columns as f32, offset: self.y.offset };
        Some(grid.gap_at(at).0)
    }

    /// Scrolls along when the main view shows another page.
    fn follow(&mut self, view: &PanelView, columns: usize, size: f32) {
        // One chosen page loses its mark as soon as it is out of sight: otherwise a command would hit a page
        // that the user no longer thinks of. Several pages were chosen on purpose and stay.
        if self.selected.len() == 1 {
            let visible = view.status.pages.entries.get(view.visible.clone()).unwrap_or_default();
            if !visible.iter().any(|e| self.selected.contains(&e.id)) {
                self.selected.clear();
            }
        }
        if self.followed == Some(view.current) {
            return;
        }
        self.followed = Some(view.current);
        let top = (view.current / columns) as f64 * f64::from(ROW);
        let (offset, size) = (self.y.offset, f64::from(size));
        if top < offset || top + f64::from(ROW) > offset + size {
            // Gliding past thousands of pages would draw them all on the way.
            let target = (top - size / 2.0 + f64::from(ROW) / 2.0).max(0.0);
            if (target - offset).abs() < 2.0 * size { self.y.glide(target) } else { self.y.jump(target) }
        }
    }

    /// Draws one page; returns pictures that are missing.
    #[allow(clippy::too_many_arguments)]
    fn page(
        &self,
        ui: &Ui,
        view: &PanelView,
        cache: &mut TileCache,
        page: usize,
        area: Rect,
        cell: Rect,
        hovered: bool,
    ) -> Vec<TileId> {
        let painter = ui.painter_at(cell.intersect(area));
        let ppp = ui.ctx().pixels_per_point();
        let entry = &view.status.pages.entries[page];
        let is_current = page == view.current;
        let box_ = Rect::from_center_size(pos2(cell.center().x, cell.top() + PICTURE.y / 2.0), PICTURE);
        let zoom = (PICTURE.x / entry.width).min(PICTURE.y / entry.height);
        let size = vec2(entry.width, entry.height) * zoom;
        let min = box_.center() - size / 2.0;
        let rect = Rect::from_min_size(pos2((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp), size);

        let visuals = ui.visuals();
        let fill = if self.selected.contains(&entry.id) {
            visuals.selection.bg_fill.gamma_multiply(if view.active { 1.0 } else { 0.55 })
        } else if hovered {
            visuals.widgets.hovered.weak_bg_fill
        } else {
            Color32::TRANSPARENT
        };
        painter.rect_filled(cell.shrink2(vec2(4.0, 0.0)).translate(vec2(0.0, -4.0)), 6.0, fill);
        let scale = zoom * ppp;
        // A thumbnail is one picture whatever the page consists of.
        let whole = Rect::from_min_size(pos2(0.0, 0.0), size * ppp);
        // While a large drawing is being edited, its thumbnail can wait: it takes longer than all the rest.
        let waits = entry.layers.is_some();
        let needed = match waits {
            true => Vec::new(),
            false => cache.needed(view.session.id(), view.renderer, entry, scale, whole, &[]),
        };
        let is_sharp = !waits && needed.iter().all(|(_, missing)| !missing);
        if is_sharp {
            cache.is_complete(entry, Spot::Panel);
        }
        let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        cache.paint(&clipped, entry, rect, scale, Spot::Panel, is_sharp, &[]);
        let stroke = if is_current { Stroke::new(2.0, ACCENT) } else { visuals.widgets.noninteractive.bg_stroke };
        painter.rect_stroke(rect, 0.0, stroke, StrokeKind::Outside);
        painter.text(
            pos2(cell.center().x, cell.top() + PICTURE.y + 13.0),
            Align2::CENTER_CENTER,
            page + 1,
            FontId::proportional(12.0),
            if is_current { visuals.text_color() } else { theme::weak(ui) },
        );
        needed.into_iter().filter(|(_, missing)| *missing).map(|(id, _)| id).collect()
    }

    fn click(&mut self, ui: &Ui, pages: &PageTable, page: usize) {
        let modifiers = ui.input(|i| i.modifiers);
        let id = pages.entries[page].id;
        if modifiers.shift {
            let start = self.anchor.and_then(|a| pages.index_of_id(a)).or(self.followed).unwrap_or(page);
            let range = start.min(page)..=start.max(page);
            self.selected = pages.entries[range].iter().map(|e| e.id).collect();
            self.anchor = Some(pages.entries[start.min(pages.len() - 1)].id);
        } else if modifiers.command {
            // The page on screen counts as chosen until something is chosen explicitly.
            if self.selected.is_empty()
                && let Some(entry) = self.followed.and_then(|i| pages.entries.get(i))
                && entry.id != id
            {
                self.selected.insert(entry.id);
            }
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
            self.anchor = Some(id);
        } else {
            self.select([id]);
            self.anchor = Some(id);
        }
    }

    /// Dragging chosen pages to another place.
    fn drag(&mut self, ui: &Ui, response: &Response, grid: &Grid, pages: &PageTable, commands: &mut Vec<UiCommand>) {
        if response.drag_started_by(PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin());
            if let Some(page) = origin.and_then(|p| grid.page_at(p)) {
                let id = pages.entries[page].id;
                if !self.selected.contains(&id) {
                    self.select([id]);
                }
                self.dragging = true;
            }
        }
        if !self.dragging {
            return;
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.dragging = false;
            return;
        }
        let Some(at) = response.interact_pointer_pos().or(ui.ctx().pointer_latest_pos()) else { return };
        let (gap, line) = grid.gap_at(at);
        if !response.dragged_by(PointerButton::Primary) {
            // Released.
            self.dragging = false;
            if grid.area.expand(30.0).contains(at) {
                commands.push(UiCommand::MovePages(pages.entries.get(gap).map(|e| e.id)));
            }
            return;
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        ui.painter_at(grid.area).rect_filled(line, 1.5, ACCENT);
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, response.id.with("dragged")));
        let text = messages::page_count(self.selected.len());
        let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), Color32::WHITE);
        let label = Rect::from_min_size(at + vec2(14.0, 10.0), galley.size() + vec2(16.0, 8.0));
        painter.rect_filled(label, 5.0, ACCENT);
        painter.galley(label.min + vec2(8.0, 4.0), galley, Color32::WHITE);
        // Near the edges the list moves along.
        let edge = 48.0;
        let beyond = (at.y - grid.area.bottom() + edge).max(0.0) - (grid.area.top() + edge - at.y).max(0.0);
        if beyond != 0.0 {
            self.y.scroll_by(f64::from(beyond.clamp(-edge, edge)) * 0.35);
            ui.ctx().request_repaint();
        }
    }

    /// Buttons above the pages.
    fn tools(&self, ui: &mut Ui, view: &PanelView, commands: &mut Vec<UiCommand>) {
        let enabled = view.status.busy.is_none();
        let which = self.describe(view);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            let mut button = |symbol: &str, hint: String, command: UiCommand, mirrored: bool| {
                if theme::icon_button_full(ui, symbol, &hint, enabled, false, 28.0, mirrored).clicked() {
                    commands.push(command);
                }
            };
            button(icon::ADD, "Вставить страницы из файлов…".into(), UiCommand::InsertFiles, false);
            button(icon::ROTATE, format!("Повернуть влево: {which}"), UiCommand::RotatePages(-1), true);
            button(icon::ROTATE, format!("Повернуть вправо: {which}"), UiCommand::RotatePages(1), false);
            button(icon::EXTRACT, format!("Сохранить в новый файл: {which}"), UiCommand::ExtractPages, false);
            button(icon::DELETE, format!("Удалить: {which} (Delete)"), UiCommand::DeletePages, false);
        });
        ui.add_space(4.0);
    }

    fn describe(&self, view: &PanelView) -> String {
        match self.chosen(&view.status.pages, view.current)[..] {
            [] => String::new(),
            [page] => format!("страница {}", view.status.pages.index_of_id(page).unwrap_or(view.current) + 1),
            ref pages => messages::page_count(pages.len()),
        }
    }

    fn menu(&self, ui: &mut Ui, view: &PanelView, commands: &mut Vec<UiCommand>) {
        ui.set_min_width(250.0);
        let which = self.describe(view);
        ui.label(RichText::new(which).color(theme::weak(ui)));
        let enabled = view.status.busy.is_none();
        let mut item = |ui: &mut Ui, symbol: &str, text: &str, command: UiCommand| {
            let text = theme::icon_text(ui, symbol, text);
            if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
                commands.push(command);
            }
        };
        item(ui, icon::ROTATE, "Повернуть вправо", UiCommand::RotatePages(1));
        item(ui, icon::TURN_OVER, "Перевернуть", UiCommand::RotatePages(2));
        item(ui, icon::ROTATE_LEFT, "Повернуть влево", UiCommand::RotatePages(-1));
        ui.separator();
        item(ui, icon::PAGE, "Вставить после пустую страницу", UiCommand::InsertBlank);
        item(ui, icon::ADD, "Вставить после страницы из файлов…", UiCommand::InsertFiles);
        item(ui, icon::EXTRACT, "Сохранить в новый файл…", UiCommand::ExtractPages);
        ui.separator();
        item(ui, icon::DELETE, "Удалить", UiCommand::DeletePages);
        item(ui, icon::SELECT, "Выбрать все страницы", UiCommand::SelectAllPages);
    }
}

/// Collapsible table of contents.
#[derive(Default)]
pub struct Contents {
    source: Option<Arc<Vec<OutlineItem>>>,
    /// Items whose children are visible.
    open: HashSet<usize>,
    rows: Vec<usize>,
}

impl Contents {
    fn rebuild(&mut self, items: &[OutlineItem]) {
        self.rows.clear();
        // Depth up to which items are visible right now.
        let mut limit = 0;
        for (i, item) in items.iter().enumerate() {
            if item.depth <= limit {
                self.rows.push(i);
                limit = if self.open.contains(&i) { item.depth + 1 } else { item.depth };
            }
        }
    }

    /// Returns the target of a clicked item: page and distance from its top.
    pub fn show(&mut self, ui: &mut Ui, status: &Status) -> Option<(usize, f32)> {
        let items = &status.outline;
        if self.source.as_ref().is_none_or(|s| !Arc::ptr_eq(s, items)) {
            self.source = Some(items.clone());
            self.open = (0..items.len()).filter(|&i| items[i].is_open).collect();
            self.rebuild(items);
        }
        if items.is_empty() {
            empty_note(ui, "В этом документе нет оглавления");
            return None;
        }
        let mut target = None;
        let mut toggled = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        ScrollArea::both().auto_shrink(false).show_rows(ui, 24.0, self.rows.len(), |ui, range| {
            for row in range {
                let index = self.rows[row];
                let item = &items[index];
                let has_children = items.get(index + 1).is_some_and(|next| next.depth > item.depth);
                ui.horizontal(|ui| {
                    ui.set_height(24.0);
                    ui.add_space(4.0 + item.depth as f32 * 14.0);
                    if has_children {
                        let open = self.open.contains(&index);
                        let symbol = if open { icon::DOWN } else { icon::RIGHT };
                        let hint = if open { "Свернуть" } else { "Развернуть" };
                        if theme::icon_button_sized(ui, symbol, hint, true, false, 18.0).clicked() {
                            toggled = Some(index);
                        }
                    } else {
                        ui.add_space(24.0);
                    }
                    let text = RichText::new(item.title.trim());
                    let text = if item.page.is_none() { text.weak() } else { text };
                    let response = ui.add(Label::new(text).sense(Sense::click()).extend());
                    if response.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if response.clicked()
                        && let Some(page) = item.page
                    {
                        target = Some((page, if item.y.is_finite() { item.y.max(0.0) } else { 0.0 }));
                    }
                });
            }
        });
        if let Some(index) = toggled {
            if !self.open.remove(&index) {
                self.open.insert(index);
            }
            self.rebuild(items);
        }
        target
    }
}

/// List of search results; returns the position of a clicked one.
pub fn search_results(
    ui: &mut Ui,
    search: Option<&Arc<Search>>,
    current: Option<usize>,
    scroll: bool,
) -> Option<usize> {
    let Some(search) = search else {
        empty_note(ui, "Введите текст в поле поиска наверху");
        return None;
    };
    let count = search.hit_count();
    let (done, total) = search.progress();
    ui.add_space(4.0);
    let text = match (count, search.is_finished()) {
        (0, true) => "Ничего не найдено".to_owned(),
        (MAX_HITS.., _) => format!("Показаны первые {MAX_HITS} совпадений"),
        (_, true) => format!("Найдено: {count}"),
        (_, false) => format!("Найдено: {count}, поиск… {} %", done * 100 / total.max(1)),
    };
    egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 4)).show(ui, |ui| {
        ui.add(Label::new(RichText::new(text).color(theme::weak(ui))).wrap());
    });
    let mut clicked = None;
    const HEIGHT: f32 = 46.0;
    let mut area = ScrollArea::vertical().auto_shrink(false);
    if let Some(current) = current.filter(|_| scroll) {
        let row = HEIGHT + ui.spacing().item_spacing.y;
        area = area.vertical_scroll_offset((current as f32 * row - ui.available_height() / 2.0).max(0.0));
    }
    area.show_rows(ui, HEIGHT, count, |ui, range| {
        for (offset, (page, hit)) in search.slice(range.clone()).into_iter().enumerate() {
            let position = range.start + offset;
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click());
            let fill = if current == Some(position) {
                ui.visuals().selection.bg_fill
            } else if response.hovered() {
                ui.visuals().widgets.hovered.weak_bg_fill
            } else {
                Color32::TRANSPARENT
            };
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect.shrink2(vec2(4.0, 0.0)), 5.0, fill);
            painter.text(
                rect.right_top() + vec2(-14.0, 6.0),
                Align2::RIGHT_TOP,
                format!("стр. {}", page + 1),
                FontId::proportional(11.0),
                theme::weak(ui),
            );
            let mut job = egui::text::LayoutJob::default();
            let body = FontId::proportional(13.0);
            let plain = egui::TextFormat::simple(body.clone(), ui.visuals().text_color());
            let strong = egui::TextFormat::simple(theme::semibold(13.0), ui.visuals().strong_text_color());
            let tail: String = hit.before.chars().rev().take(18).collect::<Vec<_>>().into_iter().rev().collect();
            job.append(tail.trim_start(), 0.0, plain.clone());
            job.append(&hit.found, 0.0, strong);
            job.append(&hit.after, 0.0, plain);
            job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 28.0);
            let galley = ui.painter().layout_job(job);
            painter.galley(rect.left_top() + vec2(14.0, 22.0), galley, ui.visuals().text_color());
            if response.clicked() {
                clicked = Some(position);
            }
        }
    });
    clicked
}

/// Files attached to the document.
pub fn attached_files(ui: &mut Ui, status: &Status, commands: &mut Vec<UiCommand>) {
    let enabled = status.busy.is_none();
    egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 2)).show(ui, |ui| {
        let text = theme::icon_text(ui, icon::ADD, "Прикрепить файл…");
        if ui.add_enabled(enabled, egui::Button::new(text)).clicked() {
            commands.push(UiCommand::AttachFiles);
        }
    });
    if status.files.is_empty() {
        return empty_note(ui, "Прикреплённых файлов нет");
    }
    const HEIGHT: f32 = 44.0;
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, HEIGHT, status.files.len(), |ui, range| {
        for file in &status.files[range] {
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
            let painter = ui.painter_at(rect);
            if ui.rect_contains_pointer(rect) {
                painter.rect_filled(rect.shrink2(vec2(4.0, 0.0)), 5.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            let buttons = Rect::from_min_max(pos2(rect.right() - 68.0, rect.top()), rect.max);
            let place = |text: String, font: FontId, color: Color32, y: f32| {
                let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
                job.wrap = egui::text::TextWrapping::truncate_at_width(buttons.left() - rect.left() - 16.0);
                painter.galley(rect.left_top() + vec2(14.0, y), ui.painter().layout_job(job), color);
            };
            place(file.name.clone(), FontId::proportional(13.0), ui.visuals().text_color(), 5.0);
            let size = file.size.map(messages::file_size).unwrap_or_default();
            place(size, FontId::proportional(11.0), theme::weak(ui), 24.0);
            let hint = if file.description.is_empty() {
                file.name.clone()
            } else {
                format!("{}\n{}", file.name, file.description)
            };
            response.on_hover_text(hint);
            let mut row = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(&file.key)
                    .max_rect(buttons)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            row.spacing_mut().item_spacing.x = 2.0;
            let save = format!("Сохранить на диск: {}", file.name);
            if theme::icon_button_sized(&mut row, icon::SAVE, &save, enabled, false, 28.0).clicked() {
                commands.push(UiCommand::SaveFile(FileChoice::Listed(file.key.clone()), file.name.clone()));
            }
            let delete = format!("Удалить из документа: {}", file.name);
            if theme::icon_button_sized(&mut row, icon::DELETE, &delete, enabled, false, 28.0).clicked() {
                commands.push(UiCommand::DetachFile(file.key.clone()));
            }
        }
    });
}

fn empty_note(ui: &mut Ui, text: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).color(theme::weak(ui))));
}
