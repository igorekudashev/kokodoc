//! Changing what is on a page: pictures in single steps, text while it is being typed.
//!
//! While a text is edited or a picture is dragged, an undo operation of the document stays open. Every version of the text first takes
//! back the previous one and is then applied to the original page, so the page always shows exactly what will
//! be saved. Finishing closes the operation: the whole editing session becomes one step of the history.
//!
//! Drawing a large page again for every letter would take too long. There the changed thing is lifted off the
//! page (see [`Lifted`] and [`Layers`]): the page without it is drawn once, and then only the thing itself. When
//! the change is finished, the page is drawn as it really is.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kokodoc_mupdf::{DisplayList, Document, Error, LIST_ANNOTS, LIST_WIDGETS, Matrix, Operation, Point, Rect, Result};

use crate::actor::Actor;
use crate::content::{Editor, PageModel, TextBlock, TextChange, layout, layout_whole, read_page};
use crate::images::{self, PictureSource};
use crate::objects::{Draft, TextEdit, TextTarget, blocks, unit_quad};
use crate::pages::{Layers, PageEntry, PageId, PageKey, Thing};
use crate::render::PageWeight;
use crate::safety::guarded;
use crate::session::{Action, Shared};

/// A change of the pictures of a page. Positions are in view space; `picture` counts the pictures of the page
/// as it looked under `key`.
#[derive(Clone, Debug)]
pub(crate) enum PictureEdit {
    Add {
        source: PictureSource,
        at: Option<Point>,
    },
    /// `matrix` maps the unit square (y up) to the page.
    Place {
        key: PageKey,
        picture: usize,
        matrix: Matrix,
    },
    Replace {
        key: PageKey,
        picture: usize,
        source: PictureSource,
    },
    Remove {
        key: PageKey,
        picture: usize,
    },
}

impl PictureEdit {
    pub fn action(&self) -> Action {
        match self {
            Self::Add { .. } => Action::AddPicture,
            Self::Place { .. } | Self::Replace { .. } => Action::ChangePicture,
            Self::Remove { .. } => Action::DeletePicture,
        }
    }
}

/// A request that refers to a page that has changed in the meantime. Nothing to tell the user.
pub(crate) const OUTDATED: &str = "outdated request";

/// The next version of something that the user is changing.
#[derive(Clone, Debug)]
pub(crate) enum DraftEdit {
    Text(TextEdit),
    /// See [`PictureEdit::Place`].
    Picture {
        page: PageId,
        key: PageKey,
        picture: usize,
        matrix: Matrix,
    },
}

/// What is being changed.
enum Subject {
    Text(TextTarget, Box<TextBlock>),
    Picture(PageKey, usize),
}

impl DraftEdit {
    fn page(&self) -> PageId {
        match self {
            Self::Text(edit) => edit.page,
            Self::Picture { page, .. } => *page,
        }
    }
}

/// Something that is being changed while the user watches.
pub(crate) struct OpenDraft {
    page: PageId,
    subject: Subject,
    index: usize,
    /// The page before the change.
    before: PageEntry,
    model: PageModel,
    /// Page space -> view space.
    to_view: Matrix,
    /// An operation with changes is open.
    applied: bool,
    /// The page takes long to draw.
    is_slow: bool,
    lifted: Option<Lifted>,
}

/// What is being changed, lifted off a page that takes long to draw.
struct Lifted {
    /// The page without it; the page itself, if the thing is new.
    below: (PageKey, Arc<DisplayList>),
    hole: Rect,
    /// The last version of the thing alone.
    above: Option<(PageKey, Arc<DisplayList>)>,
    area: Rect,
    place: Matrix,
}

/// Pages that take longer than this to read are not drawn again for every version of a change.
const SLOW: Duration = Duration::from_millis(6);

impl OpenDraft {
    /// The page differs from its state before.
    pub fn is_applied(&self) -> bool {
        self.applied
    }

    fn is_about(&self, edit: &DraftEdit) -> bool {
        let same_subject = match (&self.subject, edit) {
            (Subject::Text(target, _), DraftEdit::Text(edit)) => *target == edit.target,
            (Subject::Picture(known, number), DraftEdit::Picture { key, picture, .. }) => {
                known == key && number == picture
            }
            _ => false,
        };
        self.page == edit.page() && same_subject
    }
}

impl OpenDraft {
    /// Drawing commands of a layer. They are kept here, because nobody could make them again.
    pub fn layer(&self, key: PageKey) -> Option<Arc<DisplayList>> {
        let lifted = self.lifted.as_ref()?;
        let layers = [Some(&lifted.below), lifted.above.as_ref()];
        layers.into_iter().flatten().find(|(known, _)| *known == key).map(|(_, list)| list.clone())
    }

    /// How the page is put together at the moment, if something is lifted off it.
    fn layers(&self) -> Option<Layers> {
        let lifted = self.lifted.as_ref()?;
        Some(Layers {
            below: lifted.below.0,
            original: self.before.key,
            hole: lifted.hole,
            above: lifted.above.as_ref()?.0,
            area: lifted.area,
            thing: match &self.subject {
                Subject::Text(TextTarget::New { .. }, _) => Thing::NewText,
                Subject::Text(TextTarget::Existing { index, .. }, _) => Thing::Text(*index),
                Subject::Text(TextTarget::Lines { .. }, _) => Thing::SelectedLines,
                Subject::Picture(_, index) => Thing::Picture(*index),
            },
            place: lifted.place,
        })
    }
}

/// An area of the page in view space. It is a little larger, because letters can be larger than their font says.
fn seen(area: &Rect, to_view: &Matrix) -> Rect {
    if area.x1 < area.x0 {
        return Rect::EMPTY;
    }
    let area = to_view.apply_rect(area);
    let margin = (0.5 * area.height().min(area.width())).clamp(2.0, 40.0);
    Rect::new(area.x0 - margin, area.y0 - margin, area.x1 + margin, area.y1 + margin)
}

fn find_page(entries: &[PageEntry], page: PageId, key: Option<PageKey>) -> Result<usize> {
    let found = entries.iter().position(|e| e.id == page && key.is_none_or(|k| e.key == k));
    found.ok_or_else(|| Error::new(OUTDATED))
}

fn inverse(to_view: &Matrix) -> Result<Matrix> {
    to_view.invert().ok_or_else(|| Error::new("the page uses a degenerate transform"))
}

pub(crate) fn change_picture(
    doc: &Document,
    editor: &mut Editor,
    entries: &mut [PageEntry],
    page: PageId,
    edit: &PictureEdit,
) -> Result<()> {
    let key = match edit {
        PictureEdit::Add { .. } => None,
        PictureEdit::Place { key, .. } | PictureEdit::Replace { key, .. } | PictureEdit::Remove { key, .. } => {
            Some(*key)
        }
    };
    let index = find_page(entries, page, key)?;
    let to_view = doc.page_info(index)?.to_view;
    let from_view = inverse(&to_view)?;
    let model = read_page(doc, index)?;
    let known = |picture: usize| model.images.get(picture).ok_or_else(|| Error::new(OUTDATED));
    match edit {
        PictureEdit::Add { source, at } => {
            let picture = source.embed(doc)?;
            let (width, height) = (entries[index].width, entries[index].height);
            // Large pictures leave room around them.
            let [w, h] = picture.size;
            let fit = (0.7 * width / w).min(0.7 * height / h).min(1.0);
            let (w, h) = (w * fit, h * fit);
            let middle = at.unwrap_or(Point::new(width / 2.0, height / 2.0));
            let left = (middle.x - w / 2.0).clamp(0.0, width - w);
            let top = (middle.y - h / 2.0).clamp(0.0, height - h);
            let upright = Matrix { a: 1.0, b: 0.0, c: 0.0, d: -1.0, e: left, f: top + h };
            let place = picture.filling([w, h]).then(&upright).then(&from_view);
            editor.add_picture(doc, index, &model, &picture.object, &place)?;
        }
        PictureEdit::Place { picture, matrix, .. } => {
            known(*picture)?;
            editor.place_picture(doc, index, &model, *picture, &matrix.then(&from_view))?;
        }
        PictureEdit::Replace { picture, source, .. } => {
            let old = known(*picture)?.matrix.then(&to_view);
            let new = source.embed(doc)?;
            let place = in_place_of(&old, &new).then(&from_view);
            editor.replace_picture(doc, index, &model, *picture, &new.object, &place)?;
        }
        PictureEdit::Remove { picture, .. } => {
            known(*picture)?;
            editor.remove_picture(doc, index, &model, *picture)?;
        }
    }
    entries[index].change(&doc.page_info(index)?);
    Ok(())
}

/// Fits a new picture into the frame of an old one, in view space.
fn in_place_of(old: &Matrix, new: &images::Embedded) -> Matrix {
    let quad = unit_quad(old);
    let angle = (quad.lr.y - quad.ll.y).atan2(quad.lr.x - quad.ll.x).to_degrees();
    let straight = (angle / 90.0 - (angle / 90.0).round()).abs() < 0.01;
    let bounds = quad.bounds();
    let side = |a: Point, b: Point| (a.x - b.x).hypot(a.y - b.y);
    // Pictures are often stored upside down or lying: what counts is how the frame looks.
    let (frame, angle) = if straight {
        ([bounds.width(), bounds.height()], 0.0)
    } else {
        ([side(quad.ll, quad.lr), side(quad.ll, quad.ul)], angle.to_radians())
    };
    let fit = (frame[0] / new.size[0]).min(frame[1] / new.size[1]);
    let [w, h] = [new.size[0] * fit, new.size[1] * fit];
    let (sin, cos) = angle.sin_cos();
    let middle = bounds.center();
    let turn = Matrix { a: cos, b: sin, c: sin, d: -cos, e: middle.x, f: middle.y };
    new.filling([w, h]).then(&Matrix::translate(-w / 2.0, -h / 2.0)).then(&turn)
}

/// Nobody can see a smaller movement.
fn is_same_place(a: &Matrix, b: &Matrix) -> bool {
    let differences = [a.a - b.a, a.b - b.b, a.c - b.c, a.d - b.d, a.e - b.e, a.f - b.f];
    differences.iter().all(|d| d.abs() < 1e-3)
}

impl Shared {
    /// Lifts something off a page. `hole`: where it was, in page space; `None` for something new. `remove` takes it
    /// away; that is taken back at once.
    fn lift(
        &self,
        doc: &Document,
        draft: &OpenDraft,
        hole: Option<Rect>,
        remove: impl FnOnce(&Document) -> Result<()>,
    ) -> Option<Lifted> {
        let flags = LIST_ANNOTS | LIST_WIDGETS;
        let below = match hole {
            Some(_) => {
                let _operation = doc.begin_operation("Draft").ok()?;
                remove(doc).ok()?;
                (PageKey::new(), Arc::new(doc.page_list(draft.index, flags, None).ok()?))
            }
            None => {
                let known = self.renderer().cached_list(self.id, draft.before.key);
                let list = known.or_else(|| doc.page_list(draft.index, flags, None).ok().map(Arc::new));
                (draft.before.key, list?)
            }
        };
        let hole = seen(&hole.unwrap_or(Rect::EMPTY), &draft.to_view);
        Some(Lifted { below, hole, above: None, area: Rect::EMPTY, place: Matrix::IDENTITY })
    }
}

impl Actor {
    /// Shows a new version of what is being changed.
    pub(crate) fn draft(&mut self, edit: &DraftEdit, number: u64) {
        if self.draft.as_ref().is_some_and(|d| !d.is_about(edit)) {
            self.finish_draft(true);
        }
        let answer = match self.try_draft(edit, number) {
            Ok(draft) => draft,
            Err(e) if e.message == OUTDATED => return,
            Err(e) => Draft { number, problem: Some(e.message), ..Draft::default() },
        };
        *self.shared.draft.lock() = Some(Arc::new(answer));
        self.publish(false);
    }

    fn try_draft(&mut self, edit: &DraftEdit, number: u64) -> Result<Draft> {
        let mut draft = match self.draft.take() {
            Some(draft) => draft,
            None => {
                self.prepare()?;
                self.open_draft(edit)?
            }
        };
        if draft.applied {
            self.doc.abandon_operation()?;
            draft.applied = false;
        }
        let result = guarded(|| self.apply_draft(&mut draft, edit));
        self.pages.entries[draft.index] = draft.before;
        let layers = draft.layers();
        if draft.applied || layers.is_some() {
            let info = self.doc.page_info(draft.index);
            let entry = &mut self.pages.entries[draft.index];
            entry.change(&info?);
            entry.layers = layers;
            let lists = draft.lifted.iter().flat_map(|l| [Some(&l.below), l.above.as_ref()]).flatten();
            for (key, list) in lists {
                self.shared.renderer().finish_list(self.shared.id, *key, Ok(list.clone()));
            }
        }
        self.draft = Some(draft);
        Ok(Draft { number, ..result? })
    }

    fn apply_draft(&mut self, draft: &mut OpenDraft, edit: &DraftEdit) -> Result<Draft> {
        let from_view = inverse(&draft.to_view)?;
        let (doc, index) = (&self.doc, draft.index);
        let editor = &mut self.editor;
        // A failure only means that the page is drawn in the usual way.
        let mut above = None;
        let answer = match (&draft.subject, edit) {
            (Subject::Text(_, block), DraftEdit::Text(edit)) => {
                let model = &draft.model;
                let (chars, frame) = (edit.chars_for(block), edit.frame_for(block, &from_view));
                let result = layout(doc, model, block, &chars, &frame, &mut editor.fonts)?;
                let whole = draft.is_slow.then(|| layout_whole(doc, model, block, &chars, &frame, &mut editor.fonts));
                let whole = whole.and_then(Result::ok).map(|whole| whole.change);
                if draft.lifted.is_none()
                    && let Some(whole) = &whole
                {
                    let nothing = TextChange { runs: Vec::new(), at: None, ..whole.clone() };
                    let glyphs = whole.remove.iter().map(|&g| model.glyphs[g].quad.bounds());
                    let hole = glyphs.reduce(|a, b| a.union(&b));
                    draft.lifted = self.shared.lift(doc, draft, hole, |doc| editor.apply(doc, index, model, &nothing));
                }
                let change = &result.change;
                let operation = if change.remove.is_empty() && change.runs.is_empty() {
                    None // as before
                } else {
                    let operation = doc.begin_operation("Draft")?;
                    editor.apply(doc, index, model, change)?;
                    Some(operation)
                };
                if let (Some(_), Some(whole)) = (&draft.lifted, &whole) {
                    let list = editor.text_alone(doc, model, whole, &draft.to_view).ok();
                    let offset = edit.shape.offset;
                    above = list.map(|list| (list, whole.bounds, Matrix::translate(offset.x, offset.y)));
                }
                draft.applied = operation.map(Operation::leave_open).is_some();
                Draft {
                    lines: Draft::lines(&result.lines, block.dir, &draft.to_view),
                    offset: edit.shape.offset,
                    missing: result.missing,
                    substitutes: result.substitutes,
                    ..Draft::default()
                }
            }
            (Subject::Picture(..), DraftEdit::Picture { picture, matrix, .. }) => {
                let model = &draft.model;
                let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
                let (old, new) = (model.images[*picture].matrix, matrix.then(&from_view));
                if draft.is_slow && draft.lifted.is_none() {
                    let hole = Some(old.apply_rect(&unit));
                    draft.lifted =
                        self.shared.lift(doc, draft, hole, |doc| editor.remove_picture(doc, index, model, *picture));
                }
                if !is_same_place(&old, &new) {
                    let operation = doc.begin_operation("Draft")?;
                    editor.place_picture(doc, index, model, *picture, &new)?;
                    operation.leave_open();
                    draft.applied = true;
                }
                if draft.lifted.is_some() {
                    let list = editor.picture_alone(doc, model, *picture, &new, &draft.to_view).ok();
                    above = list.map(|list| (list, new.apply_rect(&unit), *matrix));
                }
                Draft::default()
            }
            _ => Draft::default(),
        };
        if let Some(lifted) = &mut draft.lifted {
            lifted.above = above.map(|(list, area, place)| {
                (lifted.area, lifted.place) = (seen(&area, &draft.to_view), place);
                (PageKey::new(), Arc::new(list))
            });
        }
        Ok(answer)
    }

    fn open_draft(&self, edit: &DraftEdit) -> Result<OpenDraft> {
        let key = match edit {
            DraftEdit::Text(TextEdit { target: TextTarget::New { .. }, .. }) => None,
            DraftEdit::Text(TextEdit {
                target: TextTarget::Existing { key, .. } | TextTarget::Lines { key, .. },
                ..
            }) => Some(*key),
            DraftEdit::Picture { key, .. } => Some(*key),
        };
        let page = edit.page();
        let index = find_page(&self.pages.entries, page, key)?;
        let to_view = self.doc.page_info(index)?.to_view;
        let from_view = inverse(&to_view)?;
        let start = Instant::now();
        let model = read_page(&self.doc, index)?;
        let before = self.pages.entries[index];
        let list = self.shared.renderer().cached_list(self.shared.id, before.key);
        let is_heavy = list.is_some_and(|list| PageWeight::of(list.stats()) != PageWeight::Light);
        let is_slow = is_heavy || start.elapsed() > SLOW;
        let subject = match edit {
            DraftEdit::Picture { key, picture, .. } if *picture < model.images.len() => {
                Subject::Picture(*key, *picture)
            }
            DraftEdit::Picture { .. } => return Err(Error::new(OUTDATED)),
            DraftEdit::Text(edit) => {
                let block = match edit.target {
                    TextTarget::New { at } => {
                        // Upright as the reader sees it, also on turned pages.
                        let dir = from_view.apply_vector(Point::new(1.0, 0.0));
                        let length = dir.x.hypot(dir.y);
                        let size = edit.chars.first().and_then(|c| c.size).unwrap_or(12.0);
                        TextBlock::new(from_view.apply(at), Point::new(dir.x / length, dir.y / length), size)
                    }
                    TextTarget::Lines { ref glyphs, .. } => {
                        TextBlock::selected(&model, glyphs).ok_or_else(|| Error::new(OUTDATED))?
                    }
                    TextTarget::Existing { grouping, index, .. } => {
                        let mut all = blocks(&model, grouping);
                        if index >= all.len() {
                            return Err(Error::new(OUTDATED));
                        }
                        all.swap_remove(index)
                    }
                };
                Subject::Text(edit.target.clone(), Box::new(block))
            }
        };
        Ok(OpenDraft { page, subject, index, before, model, to_view, applied: false, is_slow, lifted: None })
    }

    /// Ends editing: the last version becomes a step of the history or is taken back.
    pub(crate) fn finish_draft(&mut self, keep: bool) {
        let Some(draft) = self.draft.take() else { return };
        *self.shared.draft.lock() = None;
        let is_kept = draft.applied && keep && self.doc.end_operation().is_ok();
        if is_kept && self.doc.undo_state().is_ok_and(|(position, _)| position > self.steps_done()) {
            // From now on the page is shown as it really is.
            if self.pages.entries[draft.index].layers.is_some()
                && let Ok(info) = self.doc.page_info(draft.index)
            {
                self.pages.entries[draft.index].change(&info);
            }
            let action = match draft.subject {
                Subject::Text(TextTarget::New { .. }, _) => Action::AddText,
                Subject::Text(TextTarget::Existing { .. } | TextTarget::Lines { .. }, _) => Action::EditText,
                Subject::Picture(..) => Action::ChangePicture,
            };
            self.remember(action, vec![(draft.index, draft.before)]);
        } else {
            if draft.applied && !is_kept {
                let _ = self.doc.abandon_operation();
            }
            self.pages.entries[draft.index] = draft.before;
        }
        self.publish(false);
    }

    /// Changes a text in a single step, without showing intermediate versions.
    pub(crate) fn change_text(&mut self, edit: &TextEdit) {
        self.finish_draft(true);
        self.draft(&DraftEdit::Text(edit.clone()), 0);
        self.finish_draft(true);
    }
}
