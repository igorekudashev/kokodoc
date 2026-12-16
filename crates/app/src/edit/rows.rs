//! Ctrl+click works on the source rows even while a lifted preview temporarily replaces the page.

use super::{
    ACCENT, EditMode, PageId, PageKey, PageObjects, Place, Point, Quad, Session, TextLine, Typing, covers, outline,
};
use eframe::egui::{CursorIcon, Event, PointerButton, Stroke, Ui};
use kokodoc_engine::objects::{JoinError, LineId};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct RowSelection {
    key: PageKey,
    found: Arc<PageObjects>,
    pub(super) ids: Vec<LineId>,
}

impl RowSelection {
    pub(super) fn from_text(key: PageKey, found: &Arc<PageObjects>, text: usize) -> Self {
        let ids = (0..found.texts[text].lines.len()).map(|line| LineId { text, line }).collect();
        Self { key, found: Arc::clone(found), ids }
    }

    fn toggle(&mut self, id: LineId) {
        if let Some(position) = self.ids.iter().position(|&old| old == id) {
            self.ids.remove(position);
        } else {
            self.ids.push(id);
        }
    }
}

pub(super) fn ctrl(ui: &Ui) -> bool {
    ui.input(|i| {
        i.modifiers.ctrl || i.events.iter().any(|e| {
        matches!(e, Event::PointerButton { button: PointerButton::Primary, modifiers, .. } if modifiers.ctrl)
    })
    })
}

pub(super) fn line_quad(line: &TextLine) -> Quad {
    line.quad(0.0, line.edges.last().copied().unwrap_or_default())
}

/// Adjacent rows often have overlapping ascenders and descenders. Prefer the nearest middle.
fn row_at(found: &PageObjects, p: Point, zoom: f32) -> Option<LineId> {
    let slop = 2.0 / zoom;
    let mut best = None;
    let mut distance = f32::INFINITY;
    for (text, block) in found.texts.iter().enumerate() {
        if !block.quad.bounds().expand(2.0 * slop).contains(p)
            || found.pictures.iter().any(|c| c.visible.contains(p) && covers(c, block) && c.quad().contains(p))
        {
            continue;
        }
        for (line, row) in block.lines.iter().enumerate() {
            let at = row.to_local(p);
            let width = row.edges.last().copied().unwrap_or_default();
            if at.x < -slop || at.x > width + slop || at.y < row.descent - slop || at.y > row.ascent + slop {
                continue;
            }
            let d = (at.y - 0.5 * (row.ascent + row.descent)).abs() + (-at.x).max(at.x - width).max(0.0);
            if d < distance {
                distance = d;
                best = Some(LineId { text, line });
            }
        }
    }
    best
}

impl EditMode {
    pub(super) fn point_row(
        &mut self,
        place: &Place,
        session: &Session,
        objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
        (page, id, p): (usize, PageId, Point),
        pressed: bool,
    ) {
        if let Some(t) = &self.typing {
            let note = if t.changed || t.is_new() {
                Some("Сначала завершите правку кнопкой «Готово»")
            } else if t.page != id {
                Some("Выбирайте строки на одной странице")
            } else {
                None
            };
            if note.is_some() {
                if pressed {
                    self.row_note = note;
                }
                return;
            }
        }
        let (key, found) = if let Some(rows) = &self.rows {
            (rows.key, &rows.found)
        } else if let Some((_, _, key, found)) = objects.iter().find(|(_, other, ..)| *other == id) {
            (*key, found)
        } else {
            return;
        };
        let Some(row) = row_at(found, p, place.view.zoom()) else { return };
        let quad = line_quad(&found.texts[row.text].lines[row.line]);
        outline(place.ui.painter(), place.quad(page, &quad), Stroke::new(1.5, ACCENT));
        place.ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if !pressed {
            return;
        }

        let mut next =
            self.rows.clone().unwrap_or_else(|| RowSelection { key, found: Arc::clone(found), ids: Vec::new() });
        next.toggle(row);
        if next.ids.is_empty() {
            self.finish(session);
            return;
        }
        let (target, text) = match found.join_lines(key, &next.ids) {
            Ok(pair) => pair,
            Err(error) => {
                self.row_note = Some(match error {
                    JoinError::Missing => "Выберите строки заново",
                    JoinError::DifferentScope => "Строки находятся в разных областях документа",
                    JoinError::DifferentDirection => "Выбирайте строки с одинаковым направлением",
                    JoinError::SameBaseline => "Выбирайте строки друг под другом",
                });
                return;
            }
        };
        // Until the first edit the draft is just a preview. Switching rows must never commit a draft.
        if self.typing.is_some() {
            session.finish_draft(false);
        }
        let typing = Typing::existing(id, target, Arc::new(text), 0, self.version);
        self.start_typing(typing, next, p);
        self.caret_since = place.ui.input(|i| i.time);
    }
}
