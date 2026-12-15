//! Changing what is on a page: pictures in single steps, text while it is being typed.
//!
//! While a text is edited or a picture is dragged, an undo operation of the document stays open. Every version of the text first takes
//! back the previous one and is then applied to the original page, so the page always shows exactly what will
//! be saved. Finishing closes the operation: the whole editing session becomes one step of the history.
//!
//! Interpreting a large drawing again for every letter would take too long. Such a page is interpreted once
//! without the text, and the versions of the text are drawn above it (see [`Shortcut`]). When the text is
//! finished, the page is drawn as it really is.

use std::sync::Arc;

use koko_mupdf::{DisplayList, Document, Error, LIST_ANNOTS, LIST_WIDGETS, Matrix, Point, Rect, Result};

use crate::actor::Actor;
use crate::content::{Editor, PageModel, TextBlock, TextChange, layout, read_page};
use crate::images::{self, PictureSource};
use crate::objects::{Draft, TextEdit, TextTarget, blocks, unit_quad};
use crate::pages::{Likeness, PageEntry, PageId, PageKey};
use crate::render::PageWeight;
use crate::safety::guarded;
use crate::session::Action;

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
    shortcut: Option<Shortcut>,
}

/// For pages that take long to interpret.
struct Shortcut {
    /// The page before the change.
    whole: Arc<DisplayList>,
    /// The page without what is being changed, and the glyphs that are missing in it.
    rest: Option<(Vec<usize>, Arc<DisplayList>)>,
    /// The last version and the area in which it differs from the original.
    drawn: Option<(DisplayList, Rect)>,
}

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

impl Shortcut {
    /// Makes sure that `rest` is the page without the glyphs that the change removes, or without the picture.
    fn prepare(
        &mut self,
        doc: &Document,
        editor: &mut Editor,
        index: usize,
        model: &PageModel,
        change: Option<&TextChange>,
        picture: Option<usize>,
    ) -> Result<()> {
        let removed = change.map_or(&[][..], |c| &c.remove);
        if self.rest.as_ref().is_some_and(|(known, _)| known == removed) {
            return Ok(());
        }
        let rest = if removed.is_empty() && picture.is_none() {
            self.whole.clone()
        } else {
            // Taken back at once.
            let _operation = doc.begin_operation("Draft")?;
            if let Some(change) = change {
                let nothing = TextChange { runs: Vec::new(), at: None, ..change.clone() };
                editor.apply(doc, index, model, &nothing)?;
            } else if let Some(picture) = picture {
                editor.remove_picture(doc, index, model, picture)?;
            }
            Arc::new(doc.page_list(index, LIST_ANNOTS | LIST_WIDGETS, None)?)
        };
        self.rest = Some((removed.to_vec(), rest));
        Ok(())
    }

    /// `area`: where the page differs from the original, in view space.
    fn show(&mut self, above: &DisplayList, area: Rect) {
        // Letters can be larger than their font says.
        let margin = (0.5 * area.height().min(area.width())).clamp(2.0, 40.0);
        let area = Rect::new(area.x0 - margin, area.y0 - margin, area.x1 + margin, area.y1 + margin);
        self.drawn = self.rest.as_ref().map(|(_, rest)| (rest.covered_by(above), area));
    }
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
        if draft.applied {
            let info = self.doc.page_info(draft.index);
            let entry = &mut self.pages.entries[draft.index];
            entry.change(&info?);
            if let Some((list, area)) = draft.shortcut.as_mut().and_then(|s| s.drawn.take()) {
                entry.like = Some(Likeness { key: draft.before.key, area });
                self.shared.renderer().finish_list(self.shared.id, entry.key, Ok(list));
            }
        }
        self.draft = Some(draft);
        Ok(Draft { number, ..result? })
    }

    fn apply_draft(&mut self, draft: &mut OpenDraft, edit: &DraftEdit) -> Result<Draft> {
        let from_view = inverse(&draft.to_view)?;
        let (doc, model, index) = (&self.doc, &draft.model, draft.index);
        let (answer, change) = match (&draft.subject, edit) {
            (Subject::Text(_, block), DraftEdit::Text(edit)) => {
                let (chars, frame) = (edit.chars_for(block), edit.frame_for(block, &from_view));
                let result = layout(doc, model, block, &chars, &frame, &mut self.editor.fonts)?;
                let answer = Draft {
                    lines: Draft::lines(&result.lines, block.dir, &draft.to_view),
                    missing: result.missing,
                    substitutes: result.substitutes,
                    ..Draft::default()
                };
                if result.change.remove.is_empty() && result.change.runs.is_empty() {
                    return Ok(answer); // as before
                }
                (answer, Some(result.change))
            }
            _ => (Draft::default(), None),
        };
        let editor = &mut self.editor;
        let place = match edit {
            DraftEdit::Picture { picture, matrix, .. } => Some((*picture, matrix.then(&from_view))),
            DraftEdit::Text(_) => None,
        };
        // Only a faster way to the same picture: if it does not work out, the page is drawn as usual.
        draft.shortcut = draft.shortcut.take().and_then(|mut shortcut| {
            shortcut.prepare(doc, editor, index, model, change.as_ref(), place.map(|p| p.0)).ok()?;
            Some(shortcut)
        });
        let operation = doc.begin_operation("Draft")?;
        if let Some(change) = &change {
            editor.apply(doc, index, model, change)?;
        } else if let Some((picture, place)) = place {
            editor.place_picture(doc, index, model, picture, &place)?;
        }
        draft.shortcut = draft.shortcut.take().and_then(|mut shortcut| {
            let (above, area) = if let Some(change) = &change {
                let removed = change.remove.iter().map(|&g| model.glyphs[g].quad.bounds());
                let area = removed.fold(change.bounds, |area, glyph| area.union(&glyph));
                (editor.text_alone(doc, model, change, &draft.to_view).ok()?, area)
            } else {
                let (picture, place) = place?;
                let unit = Rect::new(0.0, 0.0, 1.0, 1.0);
                let area = place.apply_rect(&unit).union(&model.images[picture].matrix.apply_rect(&unit));
                (editor.picture_alone(doc, model, picture, &place, &draft.to_view).ok()?, area)
            };
            shortcut.show(&above, draft.to_view.apply_rect(&area));
            Some(shortcut)
        });
        operation.leave_open();
        draft.applied = true;
        Ok(answer)
    }

    fn open_draft(&self, edit: &DraftEdit) -> Result<OpenDraft> {
        let key = match edit {
            DraftEdit::Text(TextEdit { target: TextTarget::New { .. }, .. }) => None,
            DraftEdit::Text(TextEdit { target: TextTarget::Existing { key, .. }, .. }) => Some(*key),
            DraftEdit::Picture { key, .. } => Some(*key),
        };
        let page = edit.page();
        let index = find_page(&self.pages.entries, page, key)?;
        let to_view = self.doc.page_info(index)?.to_view;
        let from_view = inverse(&to_view)?;
        let model = read_page(&self.doc, index)?;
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
        let before = self.pages.entries[index];
        let whole = self.shared.renderer().cached_list(self.shared.id, before.key);
        let shortcut = whole.filter(|list| PageWeight::of(list.stats()) == PageWeight::Vector).map(|whole| Shortcut {
            whole,
            rest: None,
            drawn: None,
        });
        Ok(OpenDraft { page, subject, index, before, model, to_view, applied: false, shortcut })
    }

    /// Ends editing: the last version becomes a step of the history or is taken back.
    pub(crate) fn finish_draft(&mut self, keep: bool) {
        let Some(draft) = self.draft.take() else { return };
        *self.shared.draft.lock() = None;
        let is_kept = draft.applied && keep && self.doc.end_operation().is_ok();
        if is_kept && self.doc.undo_state().is_ok_and(|(position, _)| position > self.steps_done()) {
            // From now on the page is shown as it really is.
            if self.pages.entries[draft.index].like.is_some()
                && let Ok(info) = self.doc.page_info(draft.index)
            {
                self.pages.entries[draft.index].change(&info);
            }
            let action = match draft.subject {
                Subject::Text(TextTarget::New { .. }, _) => Action::AddText,
                Subject::Text(TextTarget::Existing { .. }, _) => Action::EditText,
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
