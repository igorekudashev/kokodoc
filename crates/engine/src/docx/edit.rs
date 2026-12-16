//! Object drafts for pictures and floating labels. Body text uses the document
//! cursor in flow.rs and updates layout as the user types.
use super::{
    Book, Format, Frame, Image, Paragraph, Run, Style, bad_edit,
    layout::{Page, Piece},
    package::Media,
    page::{Omit, token},
    styles::Fonts,
};
use crate::{
    content::blocks::manual_space,
    drafts::{OUTDATED, PictureEdit},
    objects::{Draft, Grouping, TextEdit, TextTarget, unit_quad},
    pages::{PageKey, Thing},
    session::Action,
};
use kokodoc_mupdf::{DisplayList, Drawing, Error, Matrix, Point, Rect, Result};
use std::{ops::Range, sync::Arc};

pub(super) enum Foreground {
    Text(Piece),
    Picture(Media, Matrix),
}
impl Foreground {
    pub fn list(&self) -> Result<DisplayList> {
        match self {
            Self::Text(piece) => {
                Page { pieces: vec![piece.clone()], ..Default::default() }.list(&Omit::default(), true)
            }
            Self::Picture(media, matrix) => {
                let mut d = Drawing::new()?;
                media.draw(&mut d, matrix)?;
                d.finish(true)
            }
        }
    }
}

pub(super) struct Preview {
    pub omit: Omit,
    pub above: Foreground,
    pub thing: Thing,
    pub hole: Rect,
    pub area: Rect,
    pub place: Matrix,
    pub draft: Draft,
}

pub(super) struct Change {
    pub action: Action,
    updates: Updates,
    pub preview: Option<Preview>,
}

enum Updates {
    Picture(Arc<Paragraph>),
    Text {
        replacement: Arc<Paragraph>,
        ranges: Vec<(usize, Range<usize>)>,
        target: Option<(usize, usize)>,
        whole: bool,
    },
}

impl Change {
    /// A paragraph can cover many pages. While typing, measure only the visible
    /// fragment. Splice it into the full paragraph once when editing finishes.
    pub fn apply(self, book: &Book) -> Vec<Arc<Paragraph>> {
        let (replacement, ranges, target, whole) = match self.updates {
            Updates::Picture(p) => return vec![p],
            Updates::Text { replacement, ranges, target, whole } => (replacement, ranges, target, whole),
        };
        let mut updates = Vec::new();
        if target.is_none() {
            updates.push(replacement.clone());
        }
        for group in ranges.chunk_by(|a, b| a.0 == b.0) {
            let id = group[0].0;
            let p = &book.current[id];
            let mut out = (**p).clone();
            out.text.clear();
            out.runs.clear();
            let mut cursor = 0;
            for (_, range) in group {
                copy(&mut out, p, cursor..range.start);
                let at = out.text.len();
                if target == Some((id, range.start)) {
                    copy(&mut out, &replacement, 0..replacement.text.len());
                    if whole {
                        out.format = replacement.format.clone();
                    } else if !replacement.text.is_empty() && !replacement.text.ends_with(char::is_whitespace) {
                        // A soft wrap owns the space before the next unselected word.
                        // Preserve that boundary when replacing one or several lines.
                        let mut end = range.end;
                        for (_, next) in group {
                            if next.start == end {
                                end = next.end;
                            }
                        }
                        if end < p.text.len()
                            && p.text[range.start..end].ends_with(' ')
                            && !p.text[end..].starts_with(char::is_whitespace)
                        {
                            copy(&mut out, p, end - 1..end);
                        }
                    }
                }
                for image in &mut out.images {
                    if let Some(pos) = image.insert_at
                        && pos > at
                    {
                        image.insert_at = Some(out.text.len() + pos.saturating_sub(at + range.len()));
                    }
                }
                cursor = range.end;
            }
            copy(&mut out, p, cursor..p.text.len());
            out.measure();
            updates.push(Arc::new(out));
        }
        updates
    }
}

fn stale() -> Error {
    Error::new(OUTDATED)
}

fn anchor(page: &Page) -> Result<&Piece> {
    let valid = |p: &&Piece| p.p.id != usize::MAX && p.p.anchor.is_none();
    page.pieces
        .iter()
        .filter(valid)
        .find(|p| {
            p.p.scope == 0
                && p.rows.start == 0
                && p.rows.end == p.p.rows.len()
                && !p.p.rows.iter().any(|r| r.page_after)
                && p.p.format.frame.is_none()
        })
        .or_else(|| page.pieces.iter().filter(valid).find(|p| p.rows.end == p.p.rows.len()))
        .or_else(|| page.pieces.iter().find(valid))
        .ok_or_else(bad_edit)
}

impl Book {
    pub fn picture(&mut self, page: &Page, key: PageKey, edit: PictureEdit, preview: bool) -> Result<Change> {
        let action = edit.action();
        let mut layer = None;
        let mut p = match edit {
            PictureEdit::Add { source, at } => {
                let part = anchor(page)?;
                let mut p = (*part.p).clone();
                let insert_at = (part.rows.end < p.rows.len()).then(|| p.rows[part.rows.start].bytes.start);
                let (media, [w, h]) = Media::new(source)?;
                let (width, height) = (page.paper.width, page.paper.height);
                let scale = (0.7 * width / w as f32).min(0.7 * height / h as f32).min(0.75);
                let (w, h) = (scale * w as f32, scale * h as f32);
                let at = at.unwrap_or(Point::new(width * 0.5, height * 0.5));
                let x = (at.x - w * 0.5).clamp(0., width - w);
                let y = (at.y - h * 0.5).clamp(0., height - h);
                let matrix = Matrix::new(w, 0., 0., -h, x, y + h);
                let id = self.next_image;
                self.next_image = id.checked_add(1).ok_or_else(bad_edit)?;
                p.images.push(Image { slot: None, insert_at, id, media, inline: false, behind: false, matrix });
                p
            }
            PictureEdit::Place { key: k, picture, .. }
            | PictureEdit::Replace { key: k, picture, .. }
            | PictureEdit::Remove { key: k, picture } => {
                if key != k {
                    return Err(stale());
                }
                let images = page.pictures();
                let found = images.iter().filter(|i| i.id != usize::MAX).nth(picture).ok_or_else(stale)?;
                let mut p = (*self.current[found.id]).clone();
                let pic = &mut p.images[found.index];
                match edit {
                    PictureEdit::Place { matrix, .. } => {
                        if !matrix.det().is_finite() || matrix.det().abs() < 0.0001 {
                            return Err(bad_edit());
                        }
                        if preview {
                            layer = Some(Preview {
                                omit: Omit { picture: Some((found.id, found.index)), ..Default::default() },
                                above: Foreground::Picture(pic.media.clone(), matrix),
                                thing: Thing::Picture(picture),
                                hole: unit_quad(&found.matrix).bounds().expand(2.),
                                area: unit_quad(&matrix).bounds().expand(2.),
                                place: matrix,
                                draft: Draft::default(),
                            });
                        }
                        pic.inline = false;
                        pic.matrix = matrix;
                    }
                    PictureEdit::Replace { source, .. } => pic.media = Media::new(source)?.0,
                    PictureEdit::Remove { .. } => {
                        p.images.remove(found.index);
                    }
                    _ => unreachable!(),
                }
                p
            }
        };
        p.measure();
        Ok(Change { action, updates: Updates::Picture(Arc::new(p)), preview: layer })
    }
}

struct Selection {
    parts: Vec<Piece>,
    thing: Thing,
}

impl Selection {
    fn new(page: &Page, key: PageKey, target: &TextTarget) -> Result<Self> {
        match target {
            TextTarget::New { .. } => Ok(Self { parts: vec![], thing: Thing::NewText }),
            TextTarget::Existing { key: k, index, grouping } if key == *k => {
                let part = page.groups(*grouping).into_iter().nth(*index).ok_or_else(stale)?;
                Ok(Self { parts: vec![part], thing: Thing::Text(*index) })
            }
            TextTarget::Lines { key: k, glyphs } if key == *k && !glyphs.is_empty() => {
                let rows = page.groups(Grouping::Lines);
                let mut parts = Vec::new();
                for &g in glyphs {
                    let piece = rows.iter().find(|r| token(r.p.id, r.rows.start) == g).ok_or_else(stale)?;
                    if parts.iter().any(|p: &Piece| p.p.scope != piece.p.scope || token(p.p.id, p.rows.start) == g) {
                        return Err(bad_edit());
                    }
                    parts.push(piece.clone());
                }
                Ok(Self { parts, thing: Thing::SelectedLines })
            }
            _ => Err(stale()),
        }
    }

    fn characters(&self) -> Vec<&Run> {
        let mut runs = Vec::new();
        let mut last = None;
        for piece in &self.parts {
            let p = &piece.p;
            let range = piece.range();
            let text = &p.text[range.clone()];
            if manual_space(last, text.chars().next())
                && let Some(s) = runs.last().copied()
            {
                runs.push(s)
            }
            let start = p.runs.partition_point(|r| r.bytes.end <= range.start);
            for run in p.runs[start..].iter().take_while(|r| r.bytes.start < range.end) {
                let (a, b) = (run.bytes.start.max(range.start), run.bytes.end.min(range.end));
                if a < b {
                    runs.extend(std::iter::repeat_n(run, p.text[a..b].chars().count()));
                }
            }
            last = text.chars().next_back();
        }
        runs
    }
}

pub(super) fn copy(out: &mut Paragraph, p: &Paragraph, range: Range<usize>) {
    if range.is_empty() {
        return;
    }
    let start = p.runs.partition_point(|r| r.bytes.end <= range.start);
    for r in p.runs[start..].iter().take_while(|r| r.bytes.start < range.end) {
        let text = &p.text[r.bytes.start.max(range.start)..r.bytes.end.min(range.end)];
        out.push(text, r.slot, r.style.clone(), r.link.clone());
    }
}

fn typed(out: &mut Paragraph, fonts: &mut Fonts, selected: &Selection, request: &TextEdit) -> Result<()> {
    let runs = selected.characters();
    let first = runs.first().copied();
    let mut slot = first.map_or(0, |r| r.slot);
    for c in &request.chars {
        if c.c < ' ' && !matches!(c.c, '\n' | '\t') || matches!(c.c, '\u{fffe}' | '\u{ffff}') {
            return Err(bad_edit());
        }
        let like = c.keep.or(c.like).and_then(|i| runs.get(i)).copied().or(first);
        let mut style = like.map_or(&out.base, |r| &r.style).clone();
        if let Some(id) = c.face {
            style.font = fonts.file(id)?;
        }
        if let Some(size) = c.size {
            style.size = (size.clamp(1., 500.) * 2.).round() * 0.5;
        }
        if let Some(color) = c.color {
            style.color = color
        }
        if selected.parts.len() == 1
            && let Some(r) = like
        {
            slot = slot.max(r.slot);
        }
        let link = like.and_then(|r| r.link.clone());
        out.push(c.c.encode_utf8(&mut [0; 4]), slot, style, link);
    }
    Ok(())
}

fn blank(id: usize, base: Style, at: Point, width: f32) -> Paragraph {
    Paragraph {
        id,
        owner: id,
        chain: id,
        next: None,
        following: false,
        base,
        width,
        scope: 0,
        source: None,
        anchor: None,
        format: Format { frame: Some(Frame { at, width }), ..Default::default() },
        label: String::new(),
        text: String::new(),
        runs: Vec::new(),
        images: Vec::new(),
        rows: Vec::new(),
    }
}
fn snap(v: f32) -> f32 {
    (v * 20.).round() / 20.
}

impl Book {
    pub fn text(&mut self, page: &Page, key: PageKey, request: &TextEdit, preview: bool) -> Result<Change> {
        let selection = Selection::new(page, key, &request.target)?;
        let shape = request.shape;
        let first = selection.parts.first();
        let mut omit = Omit::default();
        let mut hole = Rect::EMPTY;
        let mut target = first.map(|p| (p.p.id, p.range().start));
        let mut at = Point::default();
        let moved = shape.offset != Point::default();
        let mut ranges: Vec<(usize, Range<usize>)> = Vec::new();
        for part in &selection.parts {
            ranges.push((part.p.id, part.range()));
            if preview {
                hole = hole.union(&part.text().quad.bounds().expand(5.));
                omit.rows.extend(part.rows.clone().map(|i| token(part.p.id, i)));
            }
        }
        let base = match first {
            Some(part) => part.p.base.clone(),
            None => self.fonts.get(&Default::default())?,
        };
        let mut replacement = blank(self.current.len(), base, at, page.paper.column());
        typed(&mut replacement, &mut self.fonts, &selection, request)?;
        replacement.format.align = shape.align;
        if let Some(r) = replacement.runs.first() {
            replacement.base = r.style.clone();
        }
        let mut whole = false;
        if let Some(part) = first {
            at = part.at;
            let p = &part.p;
            whole =
                selection.parts.len() == 1 && part.range() == (0..p.text.len()) && p.images.iter().all(|i| !i.inline);
            if whole {
                replacement.format = p.format.clone();
                replacement.format.align = shape.align;
                replacement.width = p.width;
                if (shape.right - part.shape().right).abs() > 0.01 {
                    replacement.format.right = snap(p.column() - p.format.left - (shape.right - shape.left).max(1.));
                }
            } else {
                at.x += part.p.rows[part.rows.start].x + shape.left;
                let reshape = matches!(selection.thing, Thing::Text(_))
                    && (shape.align != p.format.align || (shape.right - part.shape().right).abs() > 0.01);
                if moved || reshape {
                    target = None;
                }
            }
        } else if let TextTarget::New { at: origin } = request.target {
            at = Point::new(origin.x, origin.y - replacement.base.size * 0.91);
        }
        at = Point::new(snap(at.x + shape.offset.x), snap(at.y + shape.offset.y));
        if !whole || moved {
            let width =
                if shape.wraps { snap((shape.right - shape.left).max(1.)) } else { (page.paper.width - at.x).max(12.) };
            if whole {
                replacement.format.left = 0.;
                replacement.format.right = 0.;
                at.x += first.unwrap().p.format.left;
            }
            replacement.format.frame = Some(Frame { at, width });
        }
        if target.is_none() {
            replacement.anchor = Some(anchor(page)?.p.id);
        }
        ranges.sort_by_key(|(id, r)| (*id, r.start));
        if ranges.windows(2).any(|w| w[0].0 == w[1].0 && w[0].1.end > w[1].1.start) {
            return Err(bad_edit());
        }
        if preview || target.is_none() {
            replacement.measure();
        }
        let replacement = Arc::new(replacement);
        let layer = if preview {
            let piece = Piece::full(&replacement, at);
            let text = piece.text();
            let mut draft = Draft { lines: text.lines, offset: shape.offset, ..Default::default() };
            for run in &piece.p.runs {
                for c in piece.p.text[run.bytes.clone()].chars() {
                    if !c.is_whitespace() && run.style.font.glyph(c).0 == 0 && !draft.missing.contains(&c) {
                        draft.missing.push(c);
                    }
                }
            }
            Some(Preview {
                omit,
                above: Foreground::Text(piece),
                thing: selection.thing,
                hole,
                area: text.quad.bounds().expand(6.),
                place: Matrix::translate(shape.offset.x, shape.offset.y),
                draft,
            })
        } else {
            None
        };
        let action = if first.is_some() { Action::EditText } else { Action::AddText };
        let updates = Updates::Text { replacement, ranges, target, whole };
        Ok(Change { action, updates, preview: layer })
    }
}
