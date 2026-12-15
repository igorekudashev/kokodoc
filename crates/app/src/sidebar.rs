//! The panel on the left: page thumbnails, table of contents, search results.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, FontId, Label, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};
use koko_engine::pages::PageTable;
use koko_engine::pdf::OutlineItem;
use koko_engine::render::{Renderer, TileId};
use koko_engine::search::{MAX_HITS, Search};
use koko_engine::session::{Session, Status};

use crate::scroll::Axis;
use crate::theme::{self, ACCENT, icon};
use crate::tiles::TileCache;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Pages,
    Contents,
    Search,
}

/// Page thumbnails in a grid that adapts to the width of the panel.
#[derive(Default)]
pub struct Thumbnails {
    y: Axis,
    pub selected: BTreeSet<usize>,
    /// Page from which Shift+click selects a range.
    anchor: usize,
    /// Page that was current in the last frame: the panel follows the main view.
    followed: Option<usize>,
}

const CELL: f32 = 148.0;
const PICTURE: egui::Vec2 = vec2(116.0, 150.0);
const ROW: f32 = PICTURE.y + 34.0;

impl Thumbnails {
    /// Returns missing pictures and the page that was clicked.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &Session,
        status: &Status,
        renderer: &Renderer,
        cache: &mut TileCache,
        current: usize,
    ) -> (Vec<TileId>, Option<usize>) {
        let area = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(area, Sense::click());
        let pages: &Arc<PageTable> = &status.pages;
        let columns = ((area.width() / CELL).floor() as usize).max(1);
        let rows = pages.len().div_ceil(columns);
        let height = rows as f64 * f64::from(ROW) + 8.0;
        if response.contains_pointer() {
            let delta = ui.input(|i| i.smooth_scroll_delta().y);
            self.y.scroll_by(-f64::from(delta));
        }
        if self.followed != Some(current) {
            self.followed = Some(current);
            let top = (current / columns) as f64 * f64::from(ROW);
            let (view, size) = (self.y.offset, f64::from(area.height()));
            if top < view || top + f64::from(ROW) > view + size {
                // Gliding past thousands of pages would draw them all on the way.
                let target = (top - size / 2.0 + f64::from(ROW) / 2.0).max(0.0);
                if (target - view).abs() < 2.0 * size { self.y.glide(target) } else { self.y.jump(target) }
            }
        }
        self.y.advance(ui, height, area.height());

        let painter = ui.painter_at(area);
        let ppp = ui.ctx().pixels_per_point();
        let cell = area.width() / columns as f32;
        let first = (self.y.offset / f64::from(ROW)) as usize;
        let last = ((self.y.offset + f64::from(area.height())) / f64::from(ROW)) as usize;
        let mut wanted = Vec::new();
        let mut clicked = None;
        let pointer = response.hover_pos();
        for row in first..(last + 1).min(rows) {
            for column in 0..columns {
                let page = row * columns + column;
                let Some(entry) = pages.entries.get(page) else { break };
                let top = area.top() + 8.0 + (row as f64 * f64::from(ROW) - self.y.offset) as f32;
                let frame = Rect::from_min_size(pos2(area.left() + column as f32 * cell, top), vec2(cell, ROW));
                let box_ = Rect::from_center_size(pos2(frame.center().x, top + PICTURE.y / 2.0), PICTURE);
                let zoom = (PICTURE.x / entry.width).min(PICTURE.y / entry.height);
                let size = vec2(entry.width, entry.height) * zoom;
                let min = box_.center() - size / 2.0;
                let rect = Rect::from_min_size(pos2((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp), size);

                let is_selected = self.selected.contains(&page);
                if is_selected {
                    painter.rect_filled(
                        frame.shrink2(vec2(4.0, 0.0)).translate(vec2(0.0, -4.0)),
                        6.0,
                        ui.visuals().selection.bg_fill,
                    );
                } else if pointer.is_some_and(|p| frame.contains(p)) {
                    painter.rect_filled(
                        frame.shrink2(vec2(4.0, 0.0)).translate(vec2(0.0, -4.0)),
                        6.0,
                        ui.visuals().widgets.hovered.weak_bg_fill,
                    );
                }
                painter.rect_filled(rect, 0.0, Color32::WHITE);
                let scale = zoom * ppp;
                cache.paint(&painter.with_clip_rect(rect.intersect(area)), entry, rect, scale);
                let stroke = if page == current {
                    Stroke::new(2.0, ACCENT)
                } else {
                    ui.visuals().widgets.noninteractive.bg_stroke
                };
                painter.rect_stroke(rect, 0.0, stroke, StrokeKind::Outside);
                let color = if page == current { ui.visuals().text_color() } else { theme::weak(ui) };
                painter.text(
                    pos2(frame.center().x, top + PICTURE.y + 13.0),
                    Align2::CENTER_CENTER,
                    page + 1,
                    FontId::proportional(12.0),
                    color,
                );
                // A thumbnail is one picture whatever the page consists of.
                let whole = Rect::from_min_size(pos2(0.0, 0.0), size * ppp);
                let needed = cache.needed(session.id(), renderer, entry, scale, whole);
                wanted.extend(needed.into_iter().filter(|(_, missing)| *missing).map(|(id, _)| id));
                if response.clicked() && pointer.is_some_and(|p| frame.contains(p)) {
                    clicked = Some(page);
                }
            }
        }
        if let Some(page) = clicked {
            self.click(ui, page);
        }
        let label = self.y.is_dragged().then(|| format!("{}", first * columns + 1));
        self.y.bar(ui, response.id.with("bar"), area, height, true, label);
        (wanted, clicked)
    }

    fn click(&mut self, ui: &Ui, page: usize) {
        let modifiers = ui.input(|i| i.modifiers);
        if modifiers.shift {
            self.selected = (self.anchor.min(page)..=self.anchor.max(page)).collect();
        } else if modifiers.command {
            if !self.selected.remove(&page) {
                self.selected.insert(page);
            }
            self.anchor = page;
        } else {
            self.selected = BTreeSet::from([page]);
            self.anchor = page;
        }
        self.followed = Some(page);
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

fn empty_note(ui: &mut Ui, text: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).color(theme::weak(ui))));
}
