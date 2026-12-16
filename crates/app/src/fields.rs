//! Filling in form fields right on the page.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CursorIcon, FontId, Key, Modifiers, Painter, Popup, PopupCloseBehavior, Rect, Response, ScrollArea,
    Stroke, TextEdit, Ui, pos2,
};
use kokodoc_engine::forms::{Field, FieldKind, FieldValue};
use kokodoc_engine::pages::{PageId, PageKey};
use kokodoc_engine::session::{PageDetails, Session};

use crate::theme::{self, ACCENT};

/// A page on screen.
pub struct ShownPage {
    pub id: PageId,
    pub key: PageKey,
    pub rect: Rect,
}

/// What the view has to know after a frame.
#[derive(Default)]
pub struct Outcome {
    /// The pointer is over a field: clicks do not concern the text below.
    pub pointer_taken: bool,
    /// This part of a page has to be visible.
    pub reveal: Option<(PageId, kokodoc_engine::pdf::Rect)>,
}

/// A field whose contents are being changed.
struct Open {
    page: PageId,
    field: Field,
    text: String,
    /// It has appeared in this frame.
    is_new: bool,
}

#[derive(Default)]
pub struct Fields {
    open: Option<Open>,
    /// Fields of visible pages. A page that has just changed keeps its old ones until it is read again.
    known: HashMap<PageId, Arc<PageDetails>>,
}

fn on_screen(page: Rect, zoom: f32, r: &kokodoc_engine::pdf::Rect) -> Rect {
    Rect::from_min_max(
        page.min + egui::vec2(r.x0, r.y0) * zoom,
        pos2(page.min.x + r.x1 * zoom, page.min.y + r.y1 * zoom),
    )
}

/// Whether a field is filled in with the keyboard.
fn takes_text(field: &Field) -> bool {
    !field.read_only && matches!(field.kind, FieldKind::Text { .. } | FieldKind::Choice { .. })
}

impl Fields {
    /// A text has been typed but not been given to the document yet.
    pub fn has_changes(&self) -> bool {
        self.open.as_ref().is_some_and(|o| matches!(o.field.kind, FieldKind::Text { .. }) && o.text != o.field.value)
    }

    /// Ends typing and keeps the text.
    pub fn finish(&mut self, session: &Session) {
        let changed = self.has_changes();
        if let Some(open) = self.open.take().filter(|_| changed) {
            session.fill_field(open.page, open.field.index, FieldValue::Text(open.text));
        }
    }

    /// Marks the fields on the visible pages, handles clicks and shows the field that is being filled in.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        painter: &Painter,
        response: &Response,
        pages: &[ShownPage],
        zoom: f32,
        session: &Session,
        paper: Color32,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        self.known.retain(|id, _| pages.iter().any(|p| p.id == *id));
        for page in pages {
            if let Some(details) = session.page_details(page.key) {
                self.known.insert(page.id, details);
            }
        }
        // First the open field: a click on another one ends it.
        self.show_open(ui, painter, pages, zoom, session, &mut outcome, paper);

        let pointer = response.hover_pos().filter(|_| response.contains_pointer());
        let mut pressed = None;
        for page in pages {
            let Some(details) = self.known.get(&page.id) else { continue };
            for field in details.fields.iter().filter(|f| !f.read_only) {
                let area = on_screen(page.rect, zoom, &field.rect);
                let hovered = pointer.is_some_and(|p| area.contains(p));
                painter.rect_filled(area, 1.0, ACCENT.gamma_multiply(if hovered { 0.2 } else { 0.1 }));
                if !hovered {
                    continue;
                }
                outcome.pointer_taken = true;
                let is_text = matches!(field.kind, FieldKind::Text { .. });
                ui.ctx().set_cursor_icon(if is_text { CursorIcon::Text } else { CursorIcon::PointingHand });
                if !field.hint.is_empty() && self.open.is_none() {
                    response.clone().on_hover_text_at_pointer(&field.hint);
                }
                if response.clicked() {
                    pressed = Some((page.id, field.clone()));
                }
            }
        }
        if let Some((page, field)) = pressed {
            self.press(page, field, session);
            ui.ctx().request_repaint();
        }
        outcome
    }

    fn press(&mut self, page: PageId, field: Field, session: &Session) {
        self.finish(session);
        if matches!(field.kind, FieldKind::Check { .. } | FieldKind::Radio { .. }) {
            session.fill_field(page, field.index, FieldValue::Toggle);
        } else {
            self.open = Some(Open { page, text: field.value.clone(), field, is_new: true });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn show_open(
        &mut self,
        ui: &mut Ui,
        painter: &Painter,
        pages: &[ShownPage],
        zoom: f32,
        session: &Session,
        outcome: &mut Outcome,
        paper: Color32,
    ) {
        let Some(open) = &mut self.open else { return };
        // A field that is scrolled out of sight stays open, but cannot be seen.
        let Some(page) = pages.iter().find(|p| p.id == open.page) else { return };
        let area = on_screen(page.rect, zoom, &open.field.rect);
        let is_choice = matches!(open.field.kind, FieldKind::Choice { .. });
        let done = if is_choice {
            painter.rect_stroke(area, 1.0, Stroke::new(1.5, ACCENT), egui::StrokeKind::Outside);
            open.choose(ui, area, session)
        } else {
            open.type_text(ui, painter.clip_rect(), area, zoom, paper)
        };
        open.is_new = false;
        let Some(end) = done else { return };
        let (page, index) = (open.page, open.field.index);
        match end {
            End::Cancelled => self.open = None,
            End::Done => self.finish(session),
            End::Next(forward) => {
                self.finish(session);
                if let Some(next) = self.neighbour(page, index, forward) {
                    outcome.reveal = Some((page, next.rect));
                    self.open = Some(Open { page, text: next.value.clone(), field: next, is_new: true });
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    /// The next field of the page that takes text.
    fn neighbour(&self, page: PageId, index: usize, forward: bool) -> Option<Field> {
        let fields = &self.known.get(&page)?.fields;
        let at = fields.iter().position(|f| f.index == index)?;
        if forward {
            fields[at + 1..].iter().find(|f| takes_text(f)).cloned()
        } else {
            fields[..at].iter().rfind(|f| takes_text(f)).cloned()
        }
    }
}

/// How somebody leaves a field.
enum End {
    Done,
    Cancelled,
    /// To the following field, or to the one before.
    Next(bool),
}

impl Open {
    fn id() -> egui::Id {
        egui::Id::unique("form-field")
    }

    fn type_text(&mut self, ui: &mut Ui, clip: Rect, area: Rect, zoom: f32, paper: Color32) -> Option<End> {
        let FieldKind::Text { multiline, password, limit } = self.field.kind else { return Some(End::Cancelled) };
        let height = self.field.rect.height();
        // The same rules as for the text on the page.
        let automatic = if multiline { 12.0 } else { (height - 2.0) / 1.29 };
        let size = self.field.font_size.unwrap_or(automatic).clamp(4.0, 200.0) * zoom;
        let mut edit =
            if multiline { TextEdit::multiline(&mut self.text) } else { TextEdit::singleline(&mut self.text) };
        edit = edit
            .id(Self::id())
            .font(FontId::proportional(size))
            .text_color(Color32::BLACK)
            .background_color(paper)
            .password(password)
            .char_limit(limit.unwrap_or(usize::MAX))
            .margin(egui::Margin::symmetric((2.0 * zoom) as i8, 0))
            .min_size(area.size())
            .desired_width(area.width());
        if !multiline {
            edit = edit.align(egui::Align2::LEFT_CENTER);
        }
        let leave = multiline && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area));
        child.set_clip_rect(clip);
        let response = child.put(area, edit);
        if self.is_new {
            response.request_focus();
            let end = self.text.chars().count();
            if let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), response.id) {
                let caret = egui::text::CCursorRange::one(egui::text::CCursor::new(end));
                state.cursor.set_char_range(Some(caret));
                state.store(ui.ctx(), response.id);
            }
            return None;
        }
        if leave {
            response.surrender_focus();
            return Some(End::Done);
        }
        if !response.lost_focus() && response.has_focus() {
            return None;
        }
        let pressed = |key: Key| ui.input(|i| i.key_pressed(key));
        Some(if pressed(Key::Escape) {
            End::Cancelled
        } else if pressed(Key::Tab) {
            End::Next(!ui.input(|i| i.modifiers.shift))
        } else {
            End::Done
        })
    }

    fn choose(&mut self, ui: &mut Ui, area: Rect, session: &Session) -> Option<End> {
        if self.is_new {
            return None; // the click that opened the list must not close it
        }
        let (page, index) = (self.page, self.field.index);
        let FieldKind::Choice { options, selected, editable, multiple } = &mut self.field.kind else {
            return Some(End::Cancelled);
        };
        let (mut is_open, mut choice) = (true, None);
        let mut typed = false;
        Popup::new(Self::id(), ui.ctx().clone(), area, ui.layer_id())
            .open_bool(&mut is_open)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .gap(2.0)
            .show(|ui| {
                ui.set_width(area.width().clamp(140.0, 420.0));
                if *editable {
                    let field = ui.add(theme::field(&mut self.text, "Свой вариант").desired_width(f32::INFINITY));
                    typed = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if ui.memory(|m| m.focused().is_none()) && !typed {
                        field.request_focus();
                    }
                }
                ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                        if !*multiple && ui.selectable_label(selected.is_empty(), "(не выбрано)").clicked() {
                            choice = Some(Vec::new());
                        }
                        for (i, option) in options.iter().enumerate() {
                            if ui.selectable_label(selected.contains(&i), option).clicked() {
                                let mut chosen = selected.clone();
                                if !*multiple {
                                    chosen = vec![i];
                                } else if let Some(at) = chosen.iter().position(|c| *c == i) {
                                    chosen.remove(at);
                                } else {
                                    chosen.push(i);
                                }
                                choice = Some(chosen);
                            }
                        }
                    });
                });
            });
        if let Some(chosen) = choice {
            *selected = chosen.clone();
            session.fill_field(page, index, FieldValue::Options(chosen));
            if !*multiple {
                return Some(End::Cancelled); // nothing is left to be stored
            }
        }
        if typed {
            session.fill_field(page, index, FieldValue::Text(self.text.clone()));
            return Some(End::Cancelled);
        }
        (!is_open).then_some(End::Cancelled)
    }
}
