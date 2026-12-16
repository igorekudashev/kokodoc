//! Word uses a single document cursor. Input never depends on a draft or on
//! the page texture having caught up with the last keystroke.
use super::{EditMode, Place, SELECTION};
use crate::view::PageView;
use eframe::egui::{Color32, Event, ImeEvent, Key, Painter, PointerButton, Rect, Response, Stroke, Ui};
use kokodoc_engine::{
    content::Align,
    docx::{CaretView, Input, Movement, Pick, Styling},
    pages::PageId,
    pdf::Point,
    session::{Session, Status},
};
use std::sync::Arc;

pub(super) struct WordEditor {
    pub drag: Option<(PageId, Point)>,
    last: Option<Arc<CaretView>>,
}

impl WordEditor {
    pub fn new(session: &Session) -> Self {
        Self { drag: None, last: session.word_caret() }
    }
}

impl EditMode {
    pub fn flowing(&self) -> bool {
        self.active && self.word.is_some() && self.typing.is_none() && self.picture.is_none() && !self.adding_text
    }

    pub(super) fn word_keyboard(&mut self, ui: &Ui, session: &Session) {
        let mut actions = Vec::new();
        let mut finish = false;
        ui.input_mut(|input| {
            input.events.retain(|e| {
                let action = match e {
                    Event::Text(s) | Event::Ime(ImeEvent::Commit(s)) => Input::Type(s.clone()),
                    Event::Paste(s) => Input::Paste(s.clone()),
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        let cmd = modifiers.command;
                        let shift = modifiers.shift;
                        let along = |by, forward| Input::Move { by, forward, extend: shift };
                        match key {
                            Key::Escape => {
                                finish = true;
                                return false;
                            }
                            Key::Space => return false,
                            Key::ArrowLeft | Key::ArrowRight => {
                                along(if cmd { Movement::Word } else { Movement::Character }, *key == Key::ArrowRight)
                            }
                            Key::ArrowUp | Key::ArrowDown => {
                                along(if cmd { Movement::Paragraph } else { Movement::Line }, *key == Key::ArrowDown)
                            }
                            Key::Home | Key::End => {
                                along(if cmd { Movement::Document } else { Movement::LineEdge }, *key == Key::End)
                            }
                            Key::PageUp | Key::PageDown => along(Movement::Page, *key == Key::PageDown),
                            Key::Tab if !cmd => Input::Move { by: Movement::Cell, forward: !shift, extend: false },
                            Key::Enter if cmd => Input::PageBreak,
                            Key::Enter if shift => Input::LineBreak,
                            Key::Enter => Input::Paragraph,
                            Key::Backspace | Key::Delete => Input::Delete { word: cmd, forward: *key == Key::Delete },
                            Key::A if cmd => Input::SelectAll,
                            Key::B if cmd => Input::Format(Styling::ToggleBold),
                            Key::I if cmd => Input::Format(Styling::ToggleItalic),
                            Key::U if cmd => Input::Format(Styling::ToggleUnderline),
                            Key::L if cmd => Input::Format(Styling::Align(Align::Left)),
                            Key::R if cmd => Input::Format(Styling::Align(Align::Right)),
                            Key::J if cmd => Input::Format(Styling::Align(Align::Justify)),
                            _ => return true,
                        }
                    }
                    _ => return true,
                };
                actions.push(action);
                false
            })
        });
        for action in actions {
            session.word_input(action);
        }
        if finish {
            self.set_active(false, session);
        }
    }

    pub(super) fn word_press(&mut self, session: &Session, status: &Status, page: usize, p: Point, extend: bool) {
        let id = status.pages.entries[page].id;
        session.word_input(Input::Point(id, p, if extend { Pick::Extend } else { Pick::Place }));
    }

    pub(crate) fn word_cursor(
        &mut self,
        ui: &Ui,
        response: &Response,
        view: &mut PageView,
        session: &Session,
        status: &Status,
    ) {
        let Some(word) = &mut self.word else { return };
        let primary = PointerButton::Primary;
        if word.drag.is_some() {
            if (response.dragged_by(primary) || response.drag_stopped_by(primary))
                && let Some(at) = response.interact_pointer_pos()
                && let Some((page, p)) = view.locate(at)
            {
                let id = status.pages.entries[page].id;
                if word.drag != Some((id, p)) {
                    word.drag = Some((id, p));
                    session.word_input(Input::Point(id, p, Pick::Extend));
                }
                view.scroll_drag(ui, at);
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                word.drag = None;
            }
        }
        let Some(caret) = session.word_caret() else { return };
        if word.last.as_ref().is_some_and(|last| Arc::ptr_eq(last, &caret))
            || status.pages.entries.get(caret.page).is_none_or(|e| e.key != caret.key)
        {
            return;
        }
        self.caret_since = ui.input(|i| i.time);
        if caret.reveal
            && word.drag.is_none()
            && !ui.memory(|m| m.focused().is_some())
            && !eframe::egui::Popup::is_any_open(ui.ctx())
        {
            view.reveal(caret.page, &caret.area);
        }
        word.last = Some(caret);
    }

    pub(super) fn show_word(&self, place: &Place, painter: &Painter, session: &Session, status: &Status) {
        let Some(caret) = session.word_caret() else { return };
        if caret.marked {
            for i in place.view.drawn_pages() {
                let key = status.pages.entries[i].key;
                for r in session.word_highlights(key, &caret) {
                    let rect = Rect::from_min_max(
                        place.screen(i, Point::new(r.x0, r.y0)),
                        place.screen(i, Point::new(r.x1, r.y1)),
                    );
                    painter.rect_filled(rect.intersect(place.view.page_rect(i)), 0., SELECTION);
                }
            }
        } else if place.view.drawn_pages().contains(&caret.page)
            && status.pages.entries[caret.page].key == caret.key
            && !place.ui.memory(|m| m.focused().is_some())
        {
            let time = place.ui.input(|i| i.time);
            if ((time - self.caret_since) / 0.53) as i64 % 2 == 0 {
                let r = caret.area;
                let top = place.screen(caret.page, Point::new(r.x0, r.y0));
                let bottom = place.screen(caret.page, Point::new(r.x0, r.y1));
                painter.line_segment([top, bottom], Stroke::new(1.7, Color32::from_rgb(0x14, 0x46, 0xa8)));
            }
            place.ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}
