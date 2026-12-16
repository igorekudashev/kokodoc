//! The editing mode: outlines of texts and pictures, typing right on the page, handles for moving and
//! scaling, and the bar with the properties of what is chosen.
//!
//! Everything the user does is sent to the document as a draft and drawn from the page itself, so what is on
//! the screen is always what will be saved.

pub(crate) mod bar;
mod rows;
mod word;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use eframe::egui::{
    self, Color32, CursorIcon, Event, ImeEvent, Key, Painter, PointerButton, Pos2, Rect, Response, Shape as EguiShape,
    Stroke, Ui, pos2, vec2,
};
use kokodoc_engine::content::Align;
use kokodoc_engine::objects::{Grouping, PageObjects, Picture, Shape, Text, TextLine, TextTarget, unit_quad};
use kokodoc_engine::pages::{Layers, PageId, PageKey, Thing};
use kokodoc_engine::pdf::sysfont::{system_fonts, system_fonts_if_ready};
use kokodoc_engine::pdf::{Matrix, Point, Quad};
use kokodoc_engine::session::{Session, Status};

use crate::pagemenu::Editing;
use crate::theme::ACCENT;
use crate::tiles::Lift;
use crate::typing::{Attributes, Step, StyleChange, Typing};
use crate::view::{PageView, quad_shape};

/// Distance in screen points at which handles and edges catch the pointer.
const GRAB: f32 = 7.0;
const SELECTION: Color32 = Color32::from_rgba_premultiplied(15, 35, 70, 80);

struct ChosenPicture {
    page: PageId,
    /// Appearance of the page in which the pictures were counted.
    key: PageKey,
    index: usize,
    /// Unit square (y up) -> page.
    matrix: Matrix,
}

/// What dragging does.
enum Gesture {
    Select,
    MoveText { from: Point, shape: Shape, moved: bool },
    Widen { moved: bool },
    Picture { handle: Handle, from: Point, matrix: Matrix, moved: bool },
}

/// A place on the frame of a picture in its own coordinates: 0 and 1 are edges, 0.5 is the middle.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Handle {
    x: f32,
    y: f32,
}

const INSIDE: Handle = Handle { x: 0.5, y: 0.5 };

/// The picture that is to be chosen once the changed page has been read.
struct Awaited {
    page: PageId,
    /// Where it is; the last picture of the page if unknown.
    quad: Option<Quad>,
    /// First revision that includes the completed picture operation, not a transient draft.
    ready_at: Option<Arc<AtomicU64>>,
}

impl Awaited {
    fn changed(session: &Session, page: PageId, matrix: &Matrix) -> Self {
        let ready_at = Arc::new(AtomicU64::new(u64::MAX));
        let done = Arc::clone(&ready_at);
        let shared = Arc::clone(session.shared());
        session.when_done(move || {
            done.store(shared.status().revision, Ordering::Release);
            shared.wake();
        });
        Self { page, quad: Some(unit_quad(matrix)), ready_at: Some(ready_at) }
    }

    fn pending(&self, page: PageId, revision: u64) -> bool {
        self.page == page && self.ready_at.as_ref().is_some_and(|r| r.load(Ordering::Acquire) > revision)
    }
}

/// A click made before the page model has caught up with a change.
struct TextClick {
    page: PageId,
    at: Point,
    row: bool,
}

#[derive(Default)]
pub struct EditMode {
    pub active: bool,
    word: Option<Box<word::WordEditor>>,
    grouping: Grouping,
    /// The next click on a page begins a new text.
    pub adding_text: bool,
    typing: Option<Typing>,
    rows: Option<rows::RowSelection>,
    row_note: Option<&'static str>,
    picture: Option<ChosenPicture>,
    awaited: Option<Awaited>,
    /// A regular click, optionally followed by more Ctrl+clicks on the same page.
    wanted: Vec<TextClick>,
    /// What was under the pointer when the right button was clicked.
    under: Editing,
    gesture: Option<Gesture>,
    /// The last thing that was put down. The page may need a moment to show it at its new place.
    dropped: Option<Lift>,
    /// The page under a new text, see [`Lift::original`].
    new_text_on: Option<PageKey>,
    /// Look of new text: the one used last.
    style: Attributes,
    /// Drafts are numbered without gaps over the whole life of the document.
    version: u64,
    font_filter: String,
    /// When the caret moved last: it does not blink while it moves.
    caret_since: f64,
    /// A field or a menu had the keys at the end of the last frame. What is pressed now belongs to it, even if
    /// it gives up the keys in this frame: Enter in a field must not arrive in the text as well.
    keys_taken: bool,
}

/// Geometry of the pages for drawing.
struct Place<'a> {
    ui: &'a Ui,
    view: &'a PageView,
}

impl Place<'_> {
    fn screen(&self, page: usize, p: Point) -> Pos2 {
        self.view.page_rect(page).min + vec2(p.x, p.y) * self.view.zoom()
    }

    fn quad(&self, page: usize, quad: &Quad) -> [Pos2; 4] {
        quad.corners().map(|p| self.screen(page, p))
    }
}

fn outline(painter: &Painter, points: [Pos2; 4], stroke: Stroke) {
    painter.add(EguiShape::closed_line(points.to_vec(), stroke));
}

/// A quad that is a little larger on all sides; `by` is in page units.
fn expanded(quad: &Quad, by: f32) -> Quad {
    let step = |a: Point, b: Point| {
        let length = (a.x - b.x).hypot(a.y - b.y).max(1e-6);
        Point::new((a.x - b.x) / length * by, (a.y - b.y) / length * by)
    };
    let (right, up) = (step(quad.lr, quad.ll), step(quad.ul, quad.ll));
    let moved = |p: Point, x: f32, y: f32| Point::new(p.x + right.x * x + up.x * y, p.y + right.y * x + up.y * y);
    Quad {
        ul: moved(quad.ul, -1.0, 1.0),
        ur: moved(quad.ur, 1.0, 1.0),
        ll: moved(quad.ll, -1.0, -1.0),
        lr: moved(quad.lr, 1.0, -1.0),
    }
}

impl EditMode {
    pub fn is_typing(&self) -> bool {
        self.typing.is_some()
    }

    /// A text has been changed but not finished yet.
    pub fn has_changes(&self) -> bool {
        self.typing.as_ref().is_some_and(|t| t.changed)
    }

    pub fn set_active(&mut self, active: bool, session: &Session) {
        self.finish(session);
        self.active = active;
        if session.is_docx() {
            self.word = active.then(|| Box::new(word::WordEditor::new(session)));
        }
        self.adding_text = false;
        self.picture = None;
        self.awaited = None;
        if active && system_fonts_if_ready().is_none() {
            std::thread::spawn(system_fonts);
        }
    }

    /// Chooses the picture that was just added to a page.
    pub fn await_picture(&mut self, page: PageId) {
        self.awaited = Some(Awaited { page, quad: None, ready_at: None });
    }

    /// Ends typing and keeps the text.
    pub fn finish(&mut self, session: &Session) {
        if let Some(word) = &mut self.word {
            word.drag = None;
        }
        self.gesture = None;
        self.wanted.clear();
        self.rows = None;
        self.row_note = None;
        let Some(mut typing) = self.typing.take() else { return };
        self.dropped = self.lift_of(&typing);
        self.send(&mut typing, session);
        // New text without characters leaves nothing behind.
        session.finish_draft(typing.changed && !(typing.is_new() && typing.is_empty()));
    }

    fn send(&mut self, typing: &mut Typing, session: &Session) {
        if let Some((edit, number)) = typing.take_request() {
            session.draft_text(edit, number);
        }
        self.version = self.version.max(typing.version());
    }

    /// Goes back or forward in the history of the text that is being edited.
    pub fn travel(&mut self, forward: bool) {
        if let Some(typing) = &mut self.typing {
            typing.travel(forward);
        }
    }

    /// Whether [`EditMode::travel`] would change anything.
    pub fn can_travel(&self, forward: bool) -> bool {
        self.typing.as_ref().is_some_and(|t| t.can_travel(forward))
    }

    // ---- moving things ----

    /// Where the things are that the user is moving or has just moved.
    pub fn lifts(&self) -> Vec<Lift> {
        let picture = self.picture.as_ref().filter(|_| matches!(self.gesture, Some(Gesture::Picture { .. })));
        let picture = picture.map(ChosenPicture::lift);
        let text = self.typing.as_ref().and_then(|typing| self.lift_of(typing));
        text.or(picture).into_iter().chain(self.dropped).collect()
    }

    fn lift_of(&self, typing: &Typing) -> Option<Lift> {
        let (original, thing) = match typing.target {
            TextTarget::Existing { key, index, .. } => (key, Thing::Text(index)),
            TextTarget::New { .. } => (self.new_text_on?, Thing::NewText),
            TextTarget::Lines { key, .. } => (key, Thing::SelectedLines),
        };
        let offset = typing.shape().offset;
        Some(Lift { original, thing, place: Matrix::translate(offset.x, offset.y) })
    }

    /// Moves what is being dragged. Call before the pages are painted.
    pub fn follow_pointer(
        &mut self,
        ui: &Ui,
        response: &Response,
        view: &PageView,
        session: &Session,
        status: &Status,
    ) {
        let new = self.typing.as_ref().filter(|t| t.is_new() && t.is_known());
        self.new_text_on = new.and_then(|t| layers(status, t.page)).map(|layers| layers.original);
        let page = match &self.gesture {
            Some(Gesture::Picture { .. }) => self.picture.as_ref().map(|p| p.page),
            Some(_) => self.typing.as_ref().map(|t| t.page),
            None => None,
        };
        // A final pointer move and the release can arrive in the same frame.
        let moving = response.dragged_by(PointerButton::Primary) || response.drag_stopped_by(PointerButton::Primary);
        let at = response.interact_pointer_pos().filter(|_| moving);
        if let (Some(at), Some(page)) = (at, page.and_then(|page| status.pages.index_of_id(page))) {
            let (now, free) = ui.input(|i| (i.time, i.modifiers.shift));
            self.drag(session, status, view.locate_on(page, at), now, free);
        }
    }

    // ---- the menu ----

    /// What the right button was clicked on.
    pub fn under(&self) -> Editing {
        self.under
    }

    /// Begins to edit the text at a place.
    pub fn edit_text_at(&mut self, page: PageId, at: Point) {
        self.queue_click(page, at, false);
    }

    fn queue_click(&mut self, page: PageId, at: Point, row: bool) {
        if !row || self.wanted.first().is_some_and(|first| first.page != page) {
            self.wanted.clear();
        }
        self.wanted.push(TextClick { page, at, row });
    }

    /// Begins a new text whose upper edge is at a place.
    pub fn add_text_at(&mut self, page: PageId, at: Point) {
        self.adding_text = false;
        self.picture = None;
        let size = self.style.size;
        let shape = Shape {
            offset: Point::new(0.0, 0.0),
            align: Align::Left,
            left: 0.0,
            right: 0.0,
            wraps: false,
            pitch: 1.2 * size,
        };
        let target = TextTarget::New { at: Point::new(at.x, at.y + 0.35 * size) };
        let mut typing = Typing::new(page, target, self.style.clone(), shape, self.version);
        typing.prepare();
        self.typing = Some(typing);
    }

    /// Types a text at once, as if it came from the keyboard.
    pub fn insert(&mut self, text: &str, now: f64) {
        if let Some(typing) = &mut self.typing {
            typing.insert(text, now);
            self.caret_since = now;
        }
    }

    /// The marked part of the text that is being typed; `cut` removes it.
    pub fn take_marked(&mut self, cut: bool, now: f64) -> Option<String> {
        let typing = self.typing.as_mut().filter(|t| t.has_selection())?;
        let text = typing.selected_text();
        if cut {
            typing.delete(Step::Char, false, now);
        }
        Some(text)
    }

    pub fn select_all(&mut self) {
        if let Some(typing) = &mut self.typing {
            typing.select(0..usize::MAX);
        }
    }

    pub fn delete_picture(&mut self, session: &Session) {
        if let Some(chosen) = self.picture.take() {
            session.remove_picture(chosen.page, chosen.key, chosen.index);
        }
    }

    // ---- keys ----

    /// Call at the end of every frame.
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        self.keys_taken = ctx.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ctx);
    }

    /// Handles keys that belong to the text or picture. Call before the view looks at the keyboard.
    pub fn keyboard(&mut self, ui: &Ui, session: &Session) {
        if ui.memory(|m| m.focused().is_some()) || self.keys_taken {
            return;
        }
        if let Some(typing) = &mut self.typing {
            if type_keys(ui, typing, &mut self.caret_since) {
                self.finish(session);
            }
        } else if self.picture.is_some() {
            self.picture_keys(ui, session);
        } else if self.adding_text && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.adding_text = false;
        } else if self.flowing() {
            self.word_keyboard(ui, session);
        }
    }

    fn picture_keys(&mut self, ui: &Ui, session: &Session) {
        let Some(chosen) = &self.picture else { return };
        let matrix = chosen.matrix;
        let pressed = |key: Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        if pressed(Key::Escape) {
            self.wanted.clear();
            self.awaited = None;
            self.picture = None;
            return;
        }
        if pressed(Key::Delete) || pressed(Key::Backspace) {
            return self.delete_picture(session);
        }
        let large = |key: Key| ui.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, key));
        for (arrow, x, y) in [
            (Key::ArrowLeft, -1.0, 0.0),
            (Key::ArrowRight, 1.0, 0.0),
            (Key::ArrowUp, 0.0, -1.0),
            (Key::ArrowDown, 0.0, 1.0),
        ] {
            let distance = if large(arrow) {
                10.0
            } else if pressed(arrow) {
                1.0
            } else {
                continue;
            };
            self.place_picture(session, matrix.then(&Matrix::translate(x * distance, y * distance)));
            return;
        }
    }

    /// Moves the chosen picture in one step.
    fn place_picture(&mut self, session: &Session, matrix: Matrix) {
        let Some(chosen) = &mut self.picture else { return };
        session.place_picture(chosen.page, chosen.key, chosen.index, matrix);
        chosen.matrix = matrix;
        self.awaited = Some(Awaited::changed(session, chosen.page, &matrix));
    }

    /// Page and number of the chosen picture, for commands that need a file.
    pub fn chosen_picture(&self) -> Option<(PageId, PageKey, usize)> {
        self.picture.as_ref().map(|p| (p.page, p.key, p.index))
    }

    /// Chooses the replacement at the same place once the page is ready.
    pub fn await_replacement(&mut self, session: &Session) {
        if let Some(chosen) = &self.picture {
            self.awaited = Some(Awaited::changed(session, chosen.page, &chosen.matrix));
        }
    }

    // ---- on the page ----

    /// Draws outlines, caret and handles, and handles the pointer.
    pub fn show(
        &mut self,
        ui: &Ui,
        painter: &Painter,
        response: &Response,
        view: &PageView,
        session: &Session,
        status: &Status,
    ) {
        let visible = view.drawn_pages();
        if let (Some(typing), Some(draft)) = (&mut self.typing, session.draft()) {
            typing.receive(&draft);
        }
        // The page that is being typed on changes with every letter: its outlines are not needed.
        let busy_page = self.typing.as_ref().map(|t| t.page).or(match self.gesture {
            Some(Gesture::Picture { moved: true, .. }) => self.picture.as_ref().map(|p| p.page),
            _ => None,
        });
        let mut objects: Vec<(usize, PageId, PageKey, Arc<PageObjects>)> = Vec::new();
        for page in visible {
            let entry = &status.pages.entries[page];
            if Some(entry.id) != busy_page
                && !self.awaited.as_ref().is_some_and(|a| a.pending(entry.id, status.revision))
                && entry.layers.is_none()
                && (self.word.is_none() || session.word_has_objects(entry.key))
                && let Some(found) = session.page_objects(entry.key, self.grouping)
            {
                objects.push((page, entry.id, entry.key, found));
            }
        }
        self.choose_awaited(&objects);
        // A picture that was changed from elsewhere, for example by undo, is no longer chosen.
        if let Some(chosen) = &self.picture
            && self.awaited.is_none()
            && self.gesture.is_none()
            && objects.iter().any(|(_, id, key, _)| *id == chosen.page && *key != chosen.key)
        {
            self.picture = None;
        }

        let place = Place { ui, view };
        if let Some(page) = self.wanted.first().map(|click| click.page)
            && let Some((number, ..)) = objects.iter().find(|(_, id, ..)| *id == page)
        {
            for click in std::mem::take(&mut self.wanted) {
                if click.row {
                    self.point_row(&place, session, &objects, (*number, page, click.at), true);
                } else if let Some((_, Hit::Text(index))) = hit(&objects, *number, click.at, view.zoom())
                    && (self.word.is_none() || session.word_is_frame(status.pages.entries[*number].key, index))
                {
                    self.begin_text(&objects, *number, index, click.at);
                } else if self.word.is_some() {
                    self.word_press(session, status, *number, click.at, false);
                }
            }
            // On big pages the press on the grip can arrive before the text model is ready.
            if response.is_pointer_button_down_on()
                && let Some(start) = ui.input(|i| i.pointer.press_origin().filter(|_| i.pointer.primary_down()))
                && let Some(drag @ Gesture::MoveText { .. }) =
                    self.text_gesture(&place, status, start, view.locate_on(*number, start))
            {
                self.gesture = Some(drag);
            }
        }

        let at = response.interact_pointer_pos().or(response.hover_pos());
        let hovered = at.filter(|_| response.contains_pointer()).and_then(|p| view.locate(p));
        let faint = Stroke::new(1.0, ACCENT.gamma_multiply(0.28));
        let strong = Stroke::new(1.5, ACCENT.gamma_multiply(0.8));
        if response.secondary_clicked() {
            self.look_under(session, &place, status, &objects, at);
        }
        let free = self.gesture.is_none() && !self.adding_text;
        let target = hovered.filter(|_| free).and_then(|(page, p)| hit(&objects, page, p, view.zoom()));
        for (page, _, _, found) in &objects {
            // A zoomed diagram can have thousands of labels outside the current view. Skip these before
            // looking through pictures for occlusion or allocating any outline shapes.
            let clip = painter.clip_rect().expand(2.0);
            let min = view.locate_on(*page, clip.min);
            let max = view.locate_on(*page, clip.max);
            let visible = kokodoc_engine::pdf::Rect::new(min.x, min.y, max.x, max.y).expand(3.0);
            for (i, text) in found.texts.iter().enumerate().filter(|_| self.word.is_none()) {
                let bounds = text.quad.bounds();
                if bounds.intersect(&visible).is_empty()
                    || found.pictures.iter().any(|c| c.visible.intersect(&bounds) == bounds && covers(c, text))
                {
                    continue;
                }
                let is_target = target == Some((*page, Hit::Text(i)));
                let quad = expanded(&text.quad, 1.5);
                outline(painter, place.quad(*page, &quad), if is_target { strong } else { faint });
            }
            for (i, picture) in found.pictures.iter().enumerate() {
                let quad = picture.quad();
                if quad.bounds().intersect(&visible).is_empty() {
                    continue;
                }
                let is_target = target == Some((*page, Hit::Picture(i)));
                if self.word.is_some() && !is_target {
                    continue;
                }
                outline(painter, place.quad(*page, &quad), if is_target { strong } else { faint });
            }
        }

        if self.flowing() {
            self.show_word(&place, painter, session, status);
        }
        self.show_typing(&place, painter, status);
        self.show_picture(&place, painter, status);
        self.pointer(response, &place, session, status, &objects, at, target.map(|(_, hit)| hit));
        if let Some(mut typing) = self.typing.take() {
            // A text that is lifted off the page can be dragged without asking the document.
            let is_dragged = matches!(self.gesture, Some(Gesture::MoveText { moved: true, .. }));
            if !is_dragged || !is_lifted(status, typing.page) {
                self.send(&mut typing, session);
            }
            self.typing = Some(typing);
        }
    }

    /// Remembers what the right button was clicked on, for the menu.
    fn look_under(
        &mut self,
        session: &Session,
        place: &Place,
        status: &Status,
        objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
        at: Option<Pos2>,
    ) {
        self.under = Editing::Elsewhere;
        let Some((at, (page, p))) = at.and_then(|at| Some((at, place.view.locate(at)?))) else { return };
        if let Some(typing) = &self.typing {
            if status.pages.index_of_id(typing.page) == Some(page) && self.text_gesture(place, status, at, p).is_some()
            {
                self.under = Editing::Typing { marked: typing.has_selection() };
                return;
            }
            self.finish(session);
        }
        if let Some((_, Hit::Picture(index))) = hit(objects, page, p, place.view.zoom())
            && let Some((_, id, key, found)) = objects.iter().find(|(number, ..)| *number == page)
        {
            let matrix = found.pictures[index].matrix;
            self.picture = Some(ChosenPicture { page: *id, key: *key, index, matrix });
            self.under = Editing::Picture;
        } else if self.word.is_some() {
            self.picture = None;
            let marked = session.word_caret().is_some_and(|c| c.marked);
            if !marked {
                self.word_press(session, status, page, p, false);
            }
            self.under = Editing::Typing { marked };
        }
    }

    /// Begins to edit a text with the caret at a place.
    fn begin_text(
        &mut self,
        objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
        page: usize,
        index: usize,
        at: Point,
    ) {
        let Some((_, id, key, found)) = objects.iter().find(|(number, ..)| *number == page) else { return };
        let target = TextTarget::Existing { key: *key, grouping: self.grouping, index };
        let text = Arc::new(found.texts[index].clone());
        let typing = Typing::existing(*id, target, text, 0, self.version);
        self.start_typing(typing, rows::RowSelection::from_text(*key, found, index), at);
    }

    fn start_typing(&mut self, mut typing: Typing, rows: rows::RowSelection, at: Point) {
        typing.place_caret(typing.index_at(at), false);
        typing.prepare();
        self.typing = Some(typing);
        self.rows = Some(rows);
        self.row_note = None;
        self.picture = None;
        self.awaited = None;
        self.wanted.clear();
        self.gesture = None;
    }

    fn choose_awaited(&mut self, objects: &[(usize, PageId, PageKey, Arc<PageObjects>)]) {
        let Some(awaited) = &self.awaited else { return };
        let Some((_, page, key, found)) = objects.iter().find(|(_, id, ..)| *id == awaited.page) else { return };
        let center = |q: &Quad| q.bounds().center();
        let index = match &awaited.quad {
            None => found.pictures.len().checked_sub(1),
            Some(quad) => {
                let distance = |i: &usize| {
                    let (a, b) = (center(&found.pictures[*i].quad()), center(quad));
                    (a.x - b.x).hypot(a.y - b.y)
                };
                let nearest = (0..found.pictures.len()).min_by(|a, b| distance(a).total_cmp(&distance(b)));
                nearest.filter(|i| distance(i) < 3.0)
            }
        };
        self.picture =
            index.map(|index| ChosenPicture { page: *page, key: *key, index, matrix: found.pictures[index].matrix });
        self.awaited = None;
    }

    // ---- text ----

    /// Frame of the text that is being edited: start of the first line, direction, and extent along and above.
    fn text_frame(&self) -> Option<(TextLine, Rect)> {
        let typing = self.typing.as_ref()?;
        let lines = typing.lines();
        let Some(first) = lines.first() else {
            // Nothing typed yet.
            let size = typing.base().size;
            let line = TextLine {
                chars: 0..0,
                origin: typing.layout_origin(),
                dir: Point::new(1.0, 0.0),
                edges: vec![0.0],
                ascent: 0.9 * size,
                descent: -0.22 * size,
            };
            let area = Rect::from_min_max(pos2(0.0, line.descent), pos2(size, line.ascent));
            return Some((line, area));
        };
        let mut area = Rect::NOTHING;
        for line in lines {
            let end = line.edges.last().copied().unwrap_or(0.0).max(2.0);
            for (x, y) in [(0.0, line.ascent), (end, line.descent)] {
                let p = first.to_local(line.at(x, y));
                area.extend_with(pos2(p.x, p.y));
            }
        }
        if typing.shape().wraps {
            let shape = typing.shape();
            let start = first.to_local(typing.layout_origin()).x;
            area.extend_with(pos2(start + shape.left, area.center().y));
            area.extend_with(pos2(start + shape.right, area.center().y));
        }
        Some((first.clone(), area))
    }

    fn show_typing(&self, place: &Place, painter: &Painter, status: &Status) {
        let Some(typing) = &self.typing else { return };
        let Some(page) = status.pages.index_of_id(typing.page) else { return };
        let Some((line, area)) = self.text_frame() else { return };
        let ahead = typing.ahead();
        let ahead = vec2(ahead.x, ahead.y) * place.view.zoom();
        let painter = &painter.clone();
        let rect = place.view.page_rect(page).translate(ahead);
        if !typing.changed && matches!(typing.target, TextTarget::Lines { .. }) {
            for row in typing.lines() {
                let fill = Color32::from_rgba_unmultiplied(48, 162, 240, 36);
                painter.add(quad_shape(rect, place.view.zoom(), &rows::line_quad(row), fill));
            }
        }
        for quad in typing.selection_shapes() {
            painter.add(quad_shape(rect, place.view.zoom(), &quad, SELECTION));
        }
        let pad = 4.0 / place.view.zoom();
        let corner = |x: f32, y: f32| place.screen(page, line.at(x, y)) + ahead;
        let area = area.expand(pad);
        let points = [
            corner(area.left(), area.max.y),
            corner(area.right(), area.max.y),
            corner(area.right(), area.min.y),
            corner(area.left(), area.min.y),
        ];
        outline(painter, points, Stroke::new(1.0, ACCENT));
        move_grip(painter, self.move_grip(place, page, &line, &area) + ahead);
        let widen = self.widen_grip(place, page, &line, &area) + ahead;
        painter.circle(widen, 5.0, Color32::WHITE, Stroke::new(1.5, ACCENT));

        let (foot, head) = typing.caret_shape().unwrap_or((line.at(0.0, line.descent), line.at(0.0, line.ascent)));
        let now = place.ui.input(|i| i.time);
        let blink = ((now - self.caret_since) / 0.53) as i64 % 2 == 0;
        if blink {
            let stroke = Stroke::new(2.0, Color32::from_rgb(0x14, 0x46, 0xA8));
            painter.line_segment([place.screen(page, foot) + ahead, place.screen(page, head) + ahead], stroke);
        }
        place.ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }

    fn move_grip(&self, place: &Place, page: usize, line: &TextLine, area: &Rect) -> Pos2 {
        let corner = place.screen(page, line.at(area.left(), area.max.y));
        let up = line.at(0.0, 1.0);
        let up = vec2(up.x - line.origin.x, up.y - line.origin.y);
        corner + up * 11.0
    }

    fn widen_grip(&self, place: &Place, page: usize, line: &TextLine, area: &Rect) -> Pos2 {
        place.screen(page, line.at(area.right(), area.center().y))
    }

    /// What of the text's frame is under the pointer.
    fn text_gesture(&self, place: &Place, status: &Status, at: Pos2, p: Point) -> Option<Gesture> {
        let typing = self.typing.as_ref()?;
        let page = status.pages.index_of_id(typing.page)?;
        let (line, area) = self.text_frame()?;
        let ahead = typing.ahead();
        let at = at - vec2(ahead.x, ahead.y) * place.view.zoom();
        let pad = 4.0 / place.view.zoom();
        let area = area.expand(pad);
        if self.widen_grip(place, page, &line, &area).distance(at) < GRAB + 3.0 {
            return Some(Gesture::Widen { moved: false });
        }
        let move_text = Gesture::MoveText { from: p, shape: typing.shape(), moved: false };
        if self.move_grip(place, page, &line, &area).distance(at) < 12.0 {
            return Some(move_text);
        }
        let local = line.to_local(typing.in_layout(p));
        let local = pos2(local.x, local.y);
        let border = GRAB / place.view.zoom();
        let on_border = area.expand(border).contains(local) && !area.shrink(pad * 0.6).contains(local);
        if on_border {
            return Some(move_text);
        }
        area.contains(local).then_some(Gesture::Select)
    }

    // ---- pictures ----

    fn show_picture(&self, place: &Place, painter: &Painter, status: &Status) {
        let Some(chosen) = &self.picture else { return };
        let Some(page) = status.pages.index_of_id(chosen.page) else { return };
        outline(painter, place.quad(page, &unit_quad(&chosen.matrix)), Stroke::new(1.5, ACCENT));
        for handle in HANDLES {
            let at = place.screen(page, chosen.matrix.apply(Point::new(handle.x, handle.y)));
            painter.circle(at, 5.0, Color32::WHITE, Stroke::new(1.5, ACCENT));
        }
    }

    fn picture_handle(&self, place: &Place, status: &Status, at: Pos2, target: Option<Hit>) -> Option<Handle> {
        let chosen = self.picture.as_ref()?;
        let page = status.pages.index_of_id(chosen.page)?;
        chosen.handle(at, target, |p| place.screen(page, p))
    }

    // ---- pointer ----

    #[allow(clippy::too_many_arguments)]
    fn pointer(
        &mut self,
        response: &Response,
        place: &Place,
        session: &Session,
        status: &Status,
        objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
        at: Option<Pos2>,
        target: Option<Hit>,
    ) {
        let ui = place.ui;
        let Some(at) = at else { return };
        let Some((page, p)) = place.view.locate(at) else { return };
        let own_page = |id: PageId| status.pages.index_of_id(id) == Some(page);
        let on_text_page = self.typing.as_ref().is_some_and(|t| own_page(t.page));
        let on_picture_page = self.picture.as_ref().is_some_and(|c| own_page(c.page));

        let pressed = ui.input(|i| i.pointer.primary_pressed())
            && response.contains_pointer()
            && response.is_pointer_button_down_on();
        if pressed {
            // Fields of the bar give the keys back to the page.
            ui.memory_mut(|m| m.focused().map(|id| m.surrender_focus(id)));
            self.row_note = None;
            let id = status.pages.entries[page].id;
            if self.awaited.as_ref().is_some_and(|a| a.page == id) && self.typing.is_none() && !self.adding_text {
                // Starting a draft against the old page key would silently discard the next text edit.
                self.queue_click(id, p, self.word.is_none() && rows::ctrl(ui));
                return;
            }
            self.wanted.clear();
        }
        if response.contains_pointer() && self.gesture.is_none() {
            if self.word.is_none() && !self.adding_text && rows::ctrl(ui) {
                let id = status.pages.entries[page].id;
                self.point_row(place, session, objects, (page, id, p), pressed);
                return;
            }
            let cursor = if self.adding_text {
                CursorIcon::Crosshair
            } else if on_text_page && let Some(gesture) = self.text_gesture(place, status, at, p) {
                match gesture {
                    Gesture::MoveText { .. } => CursorIcon::Move,
                    Gesture::Widen { .. } => CursorIcon::ResizeHorizontal,
                    _ => CursorIcon::Text,
                }
            } else if on_picture_page && let Some(handle) = self.picture_handle(place, status, at, target) {
                if handle == INSIDE { CursorIcon::Move } else { CursorIcon::ResizeNwSe }
            } else {
                match target {
                    Some(Hit::Text(_)) => CursorIcon::Text,
                    Some(Hit::Picture(_)) => CursorIcon::PointingHand,
                    None if self.word.is_some() => CursorIcon::Text,
                    None => CursorIcon::Default,
                }
            };
            ui.ctx().set_cursor_icon(cursor);
        }

        if pressed {
            self.press(place, session, status, objects, (page, at, p), target);
            return;
        }
        if response.dragged_by(PointerButton::Primary) {
            return; // see `follow_pointer`
        }
        if self.gesture.is_some() && !ui.input(|i| i.pointer.primary_down()) {
            self.release(session);
        }
        if self.flowing() && (response.double_clicked() || response.triple_clicked()) {
            use kokodoc_engine::docx::{Input, Pick};
            let pick = if response.triple_clicked() { Pick::Paragraph } else { Pick::Word };
            session.word_input(Input::Point(status.pages.entries[page].id, p, pick));
        }
        if let Some(typing) = self.typing.as_mut().filter(|_| on_text_page) {
            let index = typing.index_at(p);
            if response.triple_clicked() {
                typing.select(typing.line_at(index));
            } else if response.double_clicked() {
                typing.select(typing.word_at(index));
            }
        }
    }

    fn press(
        &mut self,
        place: &Place,
        session: &Session,
        status: &Status,
        objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
        (page, at, p): (usize, Pos2, Point),
        target: Option<Hit>,
    ) {
        let ui = place.ui;
        let now = ui.input(|i| i.time);
        self.caret_since = now;
        let id = status.pages.entries[page].id;
        if self.typing.as_ref().is_some_and(|t| t.page == id)
            && let Some(gesture) = self.text_gesture(place, status, at, p)
        {
            if matches!(gesture, Gesture::Select)
                && let Some(typing) = &mut self.typing
            {
                let index = typing.index_at(p);
                typing.place_caret(index, ui.input(|i| i.modifiers.shift));
            }
            self.gesture = Some(gesture);
            return;
        }
        if self.picture.as_ref().is_some_and(|c| c.page == id)
            && let Some(handle) = self.picture_handle(place, status, at, target)
            && let Some(chosen) = &self.picture
        {
            let matrix = chosen.matrix;
            self.grab_picture(session, handle, p, matrix);
            return;
        }

        self.finish(session);
        self.picture = None;
        if self.adding_text {
            return self.add_text_at(id, p);
        }
        if self.word.is_some() && !matches!(target, Some(Hit::Picture(_))) {
            if let Some(Hit::Text(index)) = target
                && session.word_is_frame(status.pages.entries[page].key, index)
            {
                self.begin_text(objects, page, index, p);
                self.gesture = Some(Gesture::Select);
            } else {
                self.word_press(session, status, page, p, ui.input(|i| i.modifiers.shift));
                self.word.as_mut().unwrap().drag = Some((id, p));
            }
            return;
        }
        let Some((_, _, key, found)) = objects.iter().find(|(number, ..)| *number == page) else { return };
        match target {
            Some(Hit::Text(index)) => {
                self.begin_text(objects, page, index, p);
                self.gesture = Some(Gesture::Select);
            }
            Some(Hit::Picture(index)) => {
                let matrix = found.pictures[index].matrix;
                self.picture = Some(ChosenPicture { page: id, key: *key, index, matrix });
                // A picture that fills the page is usually its background: it only moves when chosen before.
                let entry = &status.pages.entries[page];
                let bounds = found.pictures[index].visible;
                let is_background = bounds.width() * bounds.height() > 0.85 * entry.width * entry.height;
                if !is_background {
                    self.grab_picture(session, INSIDE, p, matrix);
                }
            }
            None => {}
        }
    }

    /// Begins to drag the chosen picture. The document hears of it at once, to have the page ready.
    fn grab_picture(&mut self, session: &Session, handle: Handle, from: Point, matrix: Matrix) {
        self.gesture = Some(Gesture::Picture { handle, from, matrix, moved: false });
        self.send_picture(session);
    }

    fn send_picture(&mut self, session: &Session) {
        let Some(chosen) = &self.picture else { return };
        self.version += 1;
        session.draft_picture(chosen.page, chosen.key, chosen.index, chosen.matrix, self.version);
    }

    fn drag(&mut self, session: &Session, status: &Status, p: Point, now: f64, free: bool) {
        match &mut self.gesture {
            Some(Gesture::Select) => {
                if let Some(typing) = &mut self.typing {
                    typing.place_caret(typing.index_at(p), true);
                    self.caret_since = now;
                }
            }
            Some(Gesture::MoveText { from, shape, moved }) => {
                let (dx, dy) = (p.x - from.x, p.y - from.y);
                let offset = Point::new(shape.offset.x + dx, shape.offset.y + dy);
                if let Some(typing) = self.typing.as_mut().filter(|_| *moved || dx.hypot(dy) > 1.0) {
                    typing.change_shape(Shape { offset, ..*shape }, !*moved, now);
                    *moved = true;
                }
            }
            Some(Gesture::Widen { moved }) => {
                let Some(typing) = &mut self.typing else { return };
                let shape = typing.shape();
                let point = typing.in_layout(p);
                let start = typing.layout_origin();
                let (right, ascent) = match typing.lines().first() {
                    Some(line) => (line.to_local(point).x - line.to_local(start).x, line.ascent),
                    None => (point.x - start.x, 0.9 * typing.base().size),
                };
                let right = right.max(shape.left + 3.0 * ascent);
                typing.change_shape(Shape { right, wraps: true, ..shape }, !*moved, now);
                *moved = true;
            }
            Some(Gesture::Picture { handle, from, matrix, moved }) => {
                let (dx, dy) = (p.x - from.x, p.y - from.y);
                if !*moved && dx.hypot(dy) < 1.0 {
                    return;
                }
                let Some(chosen) = &mut self.picture else { return };
                if status.pages.index_of_id(chosen.page).is_none() {
                    return;
                }
                let place = dragged(matrix, *handle, (dx, dy), free);
                // The button is held, but the mouse rests.
                if std::mem::replace(moved, true) && chosen.matrix == place {
                    return;
                }
                chosen.matrix = place;
                if !is_lifted(status, chosen.page) {
                    self.send_picture(session);
                }
            }
            None => {}
        }
    }

    fn release(&mut self, session: &Session) {
        let Some(Gesture::Picture { moved, .. }) = self.gesture.take() else { return };
        if moved {
            // The page may not know the last place yet.
            self.send_picture(session);
        }
        session.finish_draft(moved);
        if let Some(chosen) = self.picture.as_ref().filter(|_| moved) {
            self.dropped = Some(chosen.lift());
            self.awaited = Some(Awaited::changed(session, chosen.page, &chosen.matrix));
        }
    }
}

impl ChosenPicture {
    /// Selection should not turn a background into an invisible handle over the text.
    fn handle(&self, at: Pos2, target: Option<Hit>, screen: impl Fn(Point) -> Pos2) -> Option<Handle> {
        if matches!(target, Some(Hit::Text(_))) {
            return None;
        }
        let near = HANDLES.iter().copied().find(|h| {
            let center = screen(self.matrix.apply(Point::new(h.x, h.y)));
            center.distance(at) < GRAB + 3.0
        });
        near.or_else(|| (target == Some(Hit::Picture(self.index))).then_some(INSIDE))
    }

    fn lift(&self) -> Lift {
        Lift { original: self.key, thing: Thing::Picture(self.index), place: self.matrix }
    }
}

fn layers(status: &Status, page: PageId) -> Option<Layers> {
    status.pages.entries[status.pages.index_of_id(page)?].layers
}

/// Whether the changed thing is a picture of its own, see [`Layers`].
fn is_lifted(status: &Status, page: PageId) -> bool {
    layers(status, page).is_some()
}

/// Common in-place input handling. Returns true when the user has finished typing.
pub(crate) fn type_keys<T>(ui: &Ui, typing: &mut Typing<T>, caret_since: &mut f64) -> bool {
    let now = ui.input(|i| i.time);
    let mut finish = false;
    let mut used = false;
    let mut copied = None;
    // Everything that is used here must not reach the view or the shortcuts. The context is locked in here:
    // asking it for anything would wait forever.
    ui.input_mut(|i| {
        i.events.retain(|event| {
            let mine = match event {
                Event::Text(text) | Event::Ime(ImeEvent::Commit(text)) | Event::Paste(text) => {
                    typing.insert(text, now);
                    true
                }
                Event::Cut => {
                    if typing.has_selection() {
                        copied = Some(typing.selected_text());
                        typing.delete(Step::Char, false, now);
                    }
                    true
                }
                Event::Copy => {
                    if typing.has_selection() {
                        copied = Some(typing.selected_text());
                    }
                    true
                }
                Event::Key { key, pressed: true, modifiers, .. } => {
                    let (extend, word) = (modifiers.shift, modifiers.command);
                    let step = if word { Step::Word } else { Step::Char };
                    match key {
                        Key::Escape => finish = true,
                        Key::Enter => typing.insert("\n", now),
                        // Text events insert spaces. The physical key must not also scroll the view.
                        Key::Tab | Key::Space => {}
                        Key::ArrowLeft => typing.step(step, false, extend),
                        Key::ArrowRight => typing.step(step, true, extend),
                        Key::ArrowUp => typing.step_line(false, extend),
                        Key::ArrowDown => typing.step_line(true, extend),
                        Key::Home => typing.step(if word { Step::All } else { Step::Line }, false, extend),
                        Key::End => typing.step(if word { Step::All } else { Step::Line }, true, extend),
                        Key::Backspace => typing.delete(step, false, now),
                        Key::Delete => typing.delete(step, true, now),
                        Key::A if word => typing.select(0..usize::MAX),
                        Key::B if word => typing.change_style(&StyleChange::Bold(!typing.attributes().bold), now),
                        Key::I if word => {
                            typing.change_style(&StyleChange::Italic(!typing.attributes().italic), now);
                        }
                        _ => return modifiers.command || modifiers.alt || is_function_key(*key),
                    }
                    true
                }
                _ => false,
            };
            used |= mine;
            !mine
        });
    });
    if let Some(text) = copied {
        ui.ctx().copy_text(text);
    }
    if used {
        *caret_since = now;
    }

    finish
}

fn is_function_key(key: Key) -> bool {
    matches!(key, Key::PageUp | Key::PageDown | Key::F3 | Key::F5 | Key::F11)
}

/// Four arrows in a circle: the text can be dragged by it.
fn move_grip(painter: &Painter, at: Pos2) {
    painter.circle_filled(at, 9.0, ACCENT);
    let stroke = Stroke::new(1.2, Color32::WHITE);
    for direction in [vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(-1.0, 0.0), vec2(0.0, -1.0)] {
        let (tip, side) = (at + direction * 6.0, vec2(-direction.y, direction.x) * 2.0);
        painter.line_segment([at, tip], stroke);
        painter.line_segment([tip, tip - direction * 2.0 + side], stroke);
        painter.line_segment([tip, tip - direction * 2.0 - side], stroke);
    }
}

const HANDLES: [Handle; 8] = [
    Handle { x: 0.0, y: 0.0 },
    Handle { x: 0.5, y: 0.0 },
    Handle { x: 1.0, y: 0.0 },
    Handle { x: 1.0, y: 0.5 },
    Handle { x: 1.0, y: 1.0 },
    Handle { x: 0.5, y: 1.0 },
    Handle { x: 0.0, y: 1.0 },
    Handle { x: 0.0, y: 0.5 },
];

/// Place of a picture after one of its handles was dragged. Corners keep the proportions unless `free`.
fn dragged(matrix: &Matrix, handle: Handle, (dx, dy): (f32, f32), free: bool) -> Matrix {
    if handle == INSIDE {
        return matrix.then(&Matrix::translate(dx, dy));
    }
    // The opposite side stays where it is.
    let fixed = Point::new(1.0 - handle.x, 1.0 - handle.y);
    let (from, to) = (matrix.apply(fixed), matrix.apply(Point::new(handle.x, handle.y)));
    let moved = Point::new(to.x + dx, to.y + dy);
    let corner = handle.x != 0.5 && handle.y != 0.5;
    let (sx, sy) = if corner && !free {
        let (ax, ay) = (to.x - from.x, to.y - from.y);
        let scale = ((moved.x - from.x) * ax + (moved.y - from.y) * ay) / (ax * ax + ay * ay).max(1e-6);
        (scale, scale)
    } else {
        let Some(back) = matrix.invert() else { return *matrix };
        let p = back.apply(moved);
        let along = |p: f32, fixed: f32, handle: f32| if handle == 0.5 { 1.0 } else { (p - fixed) / (handle - fixed) };
        (along(p.x, fixed.x, handle.x), along(p.y, fixed.y, handle.y))
    };
    // Never thinner than a few points and never turned inside out.
    let least = |a: f32, b: f32| (4.0 / a.hypot(b).max(1e-6)).min(1.0);
    let (sx, sy) = (sx.max(least(matrix.a, matrix.b)), sy.max(least(matrix.c, matrix.d)));
    Matrix::translate(-fixed.x, -fixed.y)
        .then(&Matrix::scale(sx, sy))
        .then(&Matrix::translate(fixed.x, fixed.y))
        .then(matrix)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Text(usize),
    Picture(usize),
}

/// The object that the user sees at a point. Large pictures are backgrounds or watermarks: they give way to
/// text even when they are drawn above it.
fn hit(
    objects: &[(usize, PageId, PageKey, Arc<PageObjects>)],
    page: usize,
    p: Point,
    zoom: f32,
) -> Option<(usize, Hit)> {
    let (_, _, _, found) = objects.iter().find(|(number, ..)| *number == page)?;
    let reach = 2.0 / zoom;
    let area = |q: &Quad| {
        let b = q.bounds();
        b.width() * b.height()
    };
    let texts = found
        .texts
        .iter()
        .enumerate()
        .filter(|(_, t)| t.quad.bounds().expand(2.0 * reach).contains(p) && expanded(&t.quad, reach).contains(p));
    let text = texts.min_by(|(_, a), (_, b)| area(&a.quad).total_cmp(&area(&b.quad)));
    let pictures = found.pictures.iter().enumerate().filter(|(_, c)| c.quad().contains(p) && c.visible.contains(p));
    let picture = pictures.max_by_key(|(_, c)| c.order);
    Some((
        page,
        match (text, picture) {
            (Some((_, text)), Some((i, picture))) if covers(picture, text) => Hit::Picture(i),
            (Some((i, _)), _) => Hit::Text(i),
            (None, Some((i, _))) => Hit::Picture(i),
            (None, None) => return None,
        },
    ))
}

/// Whether a picture hides a text that it overlaps.
fn covers(picture: &Picture, text: &Text) -> bool {
    let (p, t) = (picture.visible, text.quad.bounds());
    let is_background = p.width() * p.height() > 12.0 * t.width() * t.height() && p.width() > 400.0;
    picture.order > text.order && !is_background
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_background_does_not_capture_text_or_other_pictures() {
        let chosen = ChosenPicture {
            page: PageId(1),
            key: PageKey(1),
            index: 3,
            matrix: Matrix::new(600.0, 0.0, 0.0, -800.0, 0.0, 800.0),
        };
        let screen = |p: Point| pos2(p.x, p.y);
        let inside = pos2(120.0, 190.0);
        assert_eq!(chosen.handle(inside, Some(Hit::Text(0)), screen), None);
        assert_eq!(chosen.handle(inside, Some(Hit::Picture(1)), screen), None);
        assert_eq!(chosen.handle(inside, Some(Hit::Picture(3)), screen), Some(INSIDE));
        assert_eq!(chosen.handle(Pos2::ZERO, Some(Hit::Text(2)), screen), None);
        assert_eq!(chosen.handle(Pos2::ZERO, None, screen), Some(Handle { x: 0.0, y: 1.0 }));
    }

    #[test]
    fn handles_scale_and_keep_the_opposite_side() {
        // A picture of 100 x 50 at (10, 20), upright: y up in the unit square, y down on the page.
        let m = Matrix::new(100.0, 0.0, 0.0, -50.0, 10.0, 70.0);
        let corner = Handle { x: 1.0, y: 0.0 };
        let scaled = dragged(&m, corner, (100.0, 50.0), false);
        let b = unit_quad(&scaled).bounds();
        assert!((b.x0 - 10.0).abs() < 1e-3 && (b.y0 - 20.0).abs() < 1e-3, "{b:?}");
        assert!((b.width() - 200.0).abs() < 1e-3 && (b.height() - 100.0).abs() < 1e-3, "{b:?}");
        let wider = dragged(&m, Handle { x: 1.0, y: 0.5 }, (50.0, 33.0), false);
        let b = unit_quad(&wider).bounds();
        assert!((b.width() - 150.0).abs() < 1e-3 && (b.height() - 50.0).abs() < 1e-3, "{b:?}");
        let crushed = dragged(&m, corner, (-500.0, -500.0), false);
        assert!(unit_quad(&crushed).bounds().width() > 3.9, "it never disappears");
        let moved = unit_quad(&dragged(&m, INSIDE, (5.0, -5.0), false)).bounds();
        assert_eq!((moved.x0, moved.y0), (15.0, 15.0));
    }
}
