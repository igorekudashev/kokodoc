//! Rewrites page content: removes glyphs and puts new text in their place.
//!
//! Removed glyphs are replaced by an equal movement of the pen, so everything that follows in the same
//! operation or text block keeps its position. New text goes into the same text block and the previous
//! state is restored after it. All other bytes of the page stay as they were.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::sync::Arc;

use kokodoc_mupdf::{DisplayList, Document, Error, Matrix, Obj, Point, Rect, Result};

use super::fonts::{FaceId, FontBook};
use super::model::*;

#[derive(Clone, Debug, PartialEq)]
pub enum RunFont {
    /// Index into [`PageModel::fonts`] and the resource name in the scope that is edited.
    Page(usize, Arc<str>),
    /// An installed font that gets embedded.
    System(FaceId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunGlyph {
    /// The character, for the Unicode table of embedded fonts.
    pub c: char,
    pub code: u32,
    pub code_len: u8,
    /// Offset from the start of the run in text space, along the text x axis.
    pub x: f32,
    /// Advance for font size 1.
    pub width: f32,
}

/// Consecutive glyphs with the same look.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub font: RunFont,
    pub size: f32,
    pub horizontal_scale: f32,
    pub render_mode: i32,
    pub fill: Color,
    pub stroke: Color,
    /// Text space -> page space.
    pub matrix: Matrix,
    pub glyphs: Vec<RunGlyph>,
}

/// One change of the page's text.
#[derive(Clone, Debug, Default)]
pub struct TextChange {
    pub scope: usize,
    /// Glyphs to remove: indices into [`PageModel::glyphs`].
    pub remove: Vec<usize>,
    pub runs: Vec<Run>,
    /// Show operation in front of which the new text is drawn; `None`: above everything else.
    pub at: Option<usize>,
    /// Area the new text needs, in page space.
    pub bounds: Rect,
}

/// Applies changes to a document and remembers what belongs to this session.
#[derive(Default)]
pub struct Editor {
    pub fonts: FontBook,
    /// Content streams and forms created during this session and not shared with other pages.
    owned: HashSet<i32>,
}

// ---- writing operators ----

/// Writes a number without trailing zeros.
fn number(out: &mut Vec<u8>, v: f32, digits: usize) {
    let mut text = format!("{v:.digits$}");
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if text == "-0" || text.is_empty() {
        text = "0".into();
    }
    out.extend_from_slice(text.as_bytes());
}

/// Writes a matrix so that it reads back exactly: following text depends on it, and even tiny errors
/// change the antialiasing of glyphs.
pub(super) fn matrix(out: &mut Vec<u8>, m: &Matrix) {
    for v in [m.a, m.b, m.c, m.d, m.e, m.f] {
        let v = if v.abs() < 1e-7 { 0.0 } else { v };
        let _ = write!(out, "{v} ");
    }
}

fn string(out: &mut Vec<u8>, bytes: &[u8], wide: bool) {
    if wide {
        out.push(b'<');
        for b in bytes {
            let _ = write!(out, "{b:02X}");
        }
        out.push(b'>');
        return;
    }
    out.push(b'(');
    for &b in bytes {
        match b {
            b'(' | b')' | b'\\' => out.extend_from_slice(&[b'\\', b]),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(b),
        }
    }
    out.push(b')');
}

/// Writes `TJ` for a list of items; neighbouring offsets are merged.
fn show_array(out: &mut Vec<u8>, items: &[ShowItem], wide: bool) {
    let mut pending = 0.0;
    out.push(b'[');
    for item in items {
        match item {
            ShowItem::Offset(n) => pending += n,
            ShowItem::Text(text) if text.is_empty() => {}
            ShowItem::Text(text) => {
                if pending != 0.0 {
                    number(out, pending, 3);
                    pending = 0.0;
                }
                string(out, text, wide);
            }
        }
    }
    if pending != 0.0 {
        number(out, pending, 3);
    }
    out.extend_from_slice(b"] TJ");
}

/// Writes the runs of a change. `before` is the state the text block is in and must be left in.
struct RunWriter<'a> {
    out: &'a mut Vec<u8>,
    /// Page space -> user space at the insertion point.
    to_user: Matrix,
    font: Option<(Vec<u8>, f32)>,
    spacing: Option<(f32, f32)>,
    horizontal_scale: Option<f32>,
    rise: Option<f32>,
    render_mode: Option<i32>,
    fill: Option<Arc<[u8]>>,
    stroke: Option<Arc<[u8]>>,
}

impl<'a> RunWriter<'a> {
    fn new(out: &'a mut Vec<u8>, to_user: Matrix, before: Option<&TextState>) -> Self {
        Self {
            out,
            to_user,
            font: before.map(|s| (s.font_name.as_bytes().to_vec(), s.size)),
            spacing: before.map(|s| (s.char_space, s.word_space)),
            horizontal_scale: before.map(|s| s.horizontal_scale),
            rise: before.map(|s| s.rise),
            render_mode: before.map(|s| s.render_mode),
            fill: before.map(|s| s.fill.code.clone()),
            stroke: before.map(|s| s.stroke.code.clone()),
        }
    }

    fn value(&mut self, v: f32, operator: &str) {
        let _ = write!(self.out, "{v} {operator} ");
    }

    fn set_font(&mut self, name: &[u8], size: f32) {
        if self.font.as_ref().is_none_or(|(n, s)| n != name || *s != size) {
            self.out.push(b'/');
            for &b in name {
                if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'.' | b',' | b'*') {
                    self.out.push(b);
                } else {
                    let _ = write!(self.out, "#{b:02X}");
                }
            }
            self.out.push(b' ');
            self.value(size, "Tf");
            self.font = Some((name.to_vec(), size));
        }
    }

    fn set_spacing(&mut self, char_space: f32, word_space: f32) {
        if self.spacing.is_none_or(|s| s.0 != char_space) {
            self.value(char_space, "Tc");
        }
        if self.spacing.is_none_or(|s| s.1 != word_space) {
            self.value(word_space, "Tw");
        }
        self.spacing = Some((char_space, word_space));
    }

    fn set_scale(&mut self, scale: f32) {
        if self.horizontal_scale != Some(scale) {
            self.value(scale * 100.0, "Tz");
            self.horizontal_scale = Some(scale);
        }
    }

    fn set_rise(&mut self, rise: f32) {
        if self.rise != Some(rise) {
            self.value(rise, "Ts");
            self.rise = Some(rise);
        }
    }

    fn set_render_mode(&mut self, mode: i32) {
        if self.render_mode != Some(mode) {
            self.value(mode as f32, "Tr");
            self.render_mode = Some(mode);
        }
    }

    fn set_colors(&mut self, fill: &Arc<[u8]>, stroke: &Arc<[u8]>) {
        for (current, new) in [(&mut self.fill, fill), (&mut self.stroke, stroke)] {
            if current.as_ref() != Some(new) {
                self.out.extend_from_slice(new);
                self.out.push(b' ');
                *current = Some(new.clone());
            }
        }
    }

    fn run(&mut self, run: &Run, font_name: &[u8]) {
        let Some(first) = run.glyphs.first() else { return };
        self.set_font(font_name, run.size);
        self.set_spacing(0.0, 0.0);
        self.set_scale(run.horizontal_scale);
        self.set_rise(0.0);
        self.set_render_mode(run.render_mode);
        self.set_colors(&run.fill.code, &run.stroke.code);
        let start = Matrix::translate(first.x, 0.0).then(&run.matrix).then(&self.to_user);
        matrix(self.out, &start);
        self.out.extend_from_slice(b"Tm ");

        let unit = run.size * run.horizontal_scale / 1000.0;
        let mut items = Vec::new();
        let mut pen = first.x;
        for g in &run.glyphs {
            let offset = (g.x - pen) / unit;
            if offset.abs() > 0.05 {
                items.push(ShowItem::Offset(-offset));
                pen = g.x;
            }
            let code = &g.code.to_be_bytes()[4 - usize::from(g.code_len)..];
            match items.last_mut() {
                Some(ShowItem::Text(text)) => text.extend_from_slice(code),
                _ => items.push(ShowItem::Text(code.to_vec())),
            }
            pen += g.width * unit * 1000.0;
        }
        show_array(self.out, &items, first.code_len > 1);
        self.out.push(b'\n');
    }
}

/// Writes a text block with the runs.
fn write_runs(out: &mut Vec<u8>, to_user: &Matrix, runs: &[Run], names: &FontNames) {
    out.extend_from_slice(b"BT ");
    let mut writer = RunWriter::new(out, *to_user, None);
    for run in runs {
        writer.run(run, names.of(&run.font));
    }
    out.extend_from_slice(b"ET ");
}

/// Resource names of embedded fonts.
struct FontNames(HashMap<FaceId, Vec<u8>>);

impl FontNames {
    fn of<'a>(&'a self, font: &'a RunFont) -> &'a [u8] {
        match font {
            RunFont::Page(_, name) => name.as_bytes(),
            RunFont::System(face) => &self.0[face],
        }
    }
}

// ---- applying a change ----

impl Editor {
    /// Puts the fonts of a change into the document; returns their resource names.
    fn embed_fonts(&mut self, doc: &Document, page: &PageModel, change: &TextChange) -> Result<FontNames> {
        let mut needed: HashMap<FaceId, Vec<(u32, char)>> = HashMap::new();
        for run in &change.runs {
            if let RunFont::System(face) = run.font {
                needed.entry(face).or_default().extend(run.glyphs.iter().map(|g| (g.code, g.c)));
            }
        }
        let mut names = HashMap::new();
        for (face, glyphs) in needed {
            let font = self.fonts.embed(doc, face, &glyphs)?;
            let resources = scope_resources_for_writing(doc, page, change.scope)?;
            names.insert(face, add_resource(doc, &resources, "Font", "KkF", &font)?.into_bytes());
        }
        Ok(FontNames(names))
    }

    /// The new text of a change that has just been applied, drawn without the rest of the page.
    pub fn text_alone(
        &mut self,
        doc: &Document,
        page: &PageModel,
        change: &TextChange,
        to_view: &Matrix,
    ) -> Result<DisplayList> {
        let names = self.embed_fonts(doc, page, change)?;
        let mut content = Vec::new();
        write_runs(&mut content, &Matrix::IDENTITY, &change.runs, &names);
        doc.content_list(&content, &scope_resources(doc, page, change.scope)?, to_view)
    }

    /// Applies a change of text to a page. Must run inside an undo operation.
    pub fn apply(&mut self, doc: &Document, index: usize, page: &PageModel, change: &TextChange) -> Result<()> {
        let scope = change.scope;
        // Fonts first: their resource names are needed in the content.
        let names = self.embed_fonts(doc, page, change)?;

        let mut removed: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for &g in &change.remove {
            removed.entry(page.glyphs[g].show).or_default().push(g);
        }

        let mut edits: Vec<(Range<usize>, Vec<u8>)> = Vec::new();
        let has_text = !change.runs.is_empty();
        let anchor = change.at.filter(|_| has_text).map(|at| &page.shows[at]);
        // Text that leaves the clipping area of its block moves out of the block.
        let inline = anchor.is_some_and(|a| {
            !a.state.font_name.is_empty()
                && contains(&a.state.clip, &change.bounds)
                && a.state.size * a.state.horizontal_scale != 0.0
        });
        if let Some(at) = change.at.filter(|_| inline) {
            removed.entry(at).or_default();
        } else if let Some((position, ctm)) = anchor.and_then(|a| outside(page, a.block, &change.bounds)) {
            let to_user = ctm.invert().ok_or_else(|| Error::new("the page uses a degenerate transform"))?;
            let mut out = b"\nq ".to_vec();
            write_runs(&mut out, &to_user, &change.runs, &names);
            out.extend_from_slice(b"Q\n");
            edits.push((position..position, out));
        } else if has_text {
            edits.extend(append_edits(page, scope, |out, to_user| write_runs(out, to_user, &change.runs, &names))?);
        }

        for (&index, glyphs) in &removed {
            let show = &page.shows[index];
            let mut out = Vec::new();
            match show.kind {
                ShowKind::Plain => {}
                ShowKind::NextLine => out.extend_from_slice(b"T* "),
                ShowKind::NextLineSpaced => {
                    for (v, operator) in [(show.state.word_space, "Tw"), (show.state.char_space, "Tc")] {
                        let _ = write!(out, "{v} {operator} ");
                    }
                    out.extend_from_slice(b"T* ");
                }
            }
            let rest = remaining_items(page, show, glyphs);
            let has_text = rest.iter().any(|i| matches!(i, ShowItem::Text(t) if !t.is_empty()));
            let needs_position = has_text || show.end_is_used;
            if inline && Some(index) == change.at {
                let state = &show.state;
                let to_user = state.ctm.invert().ok_or_else(|| Error::new("the page uses a degenerate transform"))?;
                let mut writer = RunWriter::new(&mut out, to_user, Some(state));
                for run in &change.runs {
                    writer.run(run, names.of(&run.font));
                }
                writer.set_font(state.font_name.as_bytes(), state.size);
                writer.set_spacing(state.char_space, state.word_space);
                writer.set_scale(state.horizontal_scale);
                writer.set_rise(state.rise);
                writer.set_render_mode(state.render_mode);
                writer.set_colors(&state.fill.code, &state.stroke.code);
                matrix(&mut out, &show.line_matrix);
                out.extend_from_slice(b"Tm ");
                let shift = line_offset(show);
                if needs_position && shift.abs() > 1e-4 {
                    let n = -shift * 1000.0 / (state.size * state.horizontal_scale);
                    show_array(&mut out, &[ShowItem::Offset(n)], false);
                    out.push(b' ');
                }
            }
            if needs_position {
                let wide = show.state.font.is_some_and(|f| page.fonts[f].info.code_bytes > 1);
                show_array(&mut out, &rest, wide);
            }
            edits.push((show.range.clone(), out));
        }
        self.write_scope(doc, index, page, scope, edits)
    }

    /// Replaces byte ranges of a scope and stores the result in the document.
    pub fn write_scope(
        &mut self,
        doc: &Document,
        index: usize,
        page: &PageModel,
        scope: usize,
        mut edits: Vec<(Range<usize>, Vec<u8>)>,
    ) -> Result<()> {
        edits.sort_by_key(|(range, _)| (range.start, range.end));
        match &page.scopes[scope].kind {
            ScopeKind::Page { parts } => {
                let object = doc.page_object(index)?;
                self.write_page_streams(doc, &object, &page.scopes[scope].data, parts, &edits)
            }
            ScopeKind::Form { object, name, parent, call } => {
                let data = splice(&page.scopes[scope].data, 0..page.scopes[scope].data.len(), &edits);
                if self.owned.contains(object) {
                    return doc.update_stream(&doc.object(*object)?, &data, false);
                }
                // The form may be used elsewhere: change a copy and draw that one instead.
                let original = doc.object(*object)?;
                let dict = original.copy()?;
                for key in ["Length", "Filter", "DecodeParms"] {
                    dict.remove(key)?;
                }
                let copy = doc.add_stream(&data, Some(&dict), false)?;
                self.owned.insert(copy.number().unwrap_or(0));
                let resources = scope_resources_for_writing(doc, page, *parent)?;
                let new_name = add_resource(doc, &resources, "XObject", name, &copy)?;
                let call_edit = vec![(call.clone(), format!("/{new_name} Do").into_bytes())];
                self.write_scope(doc, index, page, *parent, call_edit)
            }
        }
    }

    fn write_page_streams(
        &mut self,
        doc: &Document,
        page: &Obj,
        data: &[u8],
        parts: &[StreamPart],
        edits: &[(Range<usize>, Vec<u8>)],
    ) -> Result<()> {
        let inside =
            |part: &StreamPart, range: &Range<usize>| range.start >= part.range.start && range.end <= part.range.end;
        // An operation split between two streams: join everything into one new stream.
        if !edits.iter().all(|(range, _)| parts.iter().any(|p| inside(p, range))) {
            let stream = doc.add_stream(&splice(data, 0..data.len(), edits), None, false)?;
            self.owned.insert(stream.number().unwrap_or(0));
            return page.set("Contents", &stream);
        }
        let mut rest = edits;
        for (i, part) in parts.iter().enumerate() {
            let count = rest.iter().take_while(|(range, _)| inside(part, range)).count();
            let (mine, later) = rest.split_at(count);
            rest = later;
            if mine.is_empty() {
                continue;
            }
            let new = splice(data, part.range.clone(), mine);
            if self.owned.contains(&part.object) {
                doc.update_stream(&doc.object(part.object)?, &new, false)?;
                continue;
            }
            // Other pages may share this stream: give the page its own copy.
            let stream = doc.add_stream(&new, None, false)?;
            self.owned.insert(stream.number().unwrap_or(0));
            let contents = page.get("Contents").ok_or_else(|| Error::new("the page has no contents"))?;
            if contents.is_array() {
                let list = contents.copy()?;
                // Damaged streams are missing from `parts`, so look the position up by object.
                let at = list.items().iter().position(|o| o.number() == Some(part.object)).unwrap_or(i);
                list.set_at(at, &stream)?;
                page.set("Contents", &list)?;
            } else {
                page.set("Contents", &stream)?;
            }
        }
        Ok(())
    }
}

pub(super) fn contains(outer: &Rect, inner: &Rect) -> bool {
    let tolerance = 0.5;
    inner.x0 >= outer.x0 - tolerance
        && inner.y0 >= outer.y0 - tolerance
        && inner.x1 <= outer.x1 + tolerance
        && inner.y1 <= outer.y1 + tolerance
}

/// The nearest place after a block where `bounds` is not clipped: offset and transform valid there. `None`
/// if there is no such place, or no block at all.
pub(super) fn outside(page: &PageModel, mut block: Option<usize>, bounds: &Rect) -> Option<(usize, Matrix)> {
    while let Some(b) = block.map(|b| &page.blocks[b]) {
        if contains(&b.clip, bounds) {
            return Some((b.range.end, b.ctm));
        }
        block = b.parent;
    }
    None
}

/// Adds operations after everything else in a scope. `write` gets the transform from page space to the
/// coordinates in force there. If the existing operations leave a changed state behind, they are enclosed
/// in `q … Q`.
pub(super) fn append_edits(
    page: &PageModel,
    scope: usize,
    write: impl FnOnce(&mut Vec<u8>, &Matrix),
) -> Result<Vec<(Range<usize>, Vec<u8>)>> {
    let (first, last) = match &page.scopes[scope].kind {
        ScopeKind::Page { parts } => {
            (parts.first().map_or(0, |p| p.range.start), parts.last().map_or(0, |p| p.range.end))
        }
        ScopeKind::Form { .. } => (0, page.scopes[scope].data.len()),
    };
    let (ctm, clip) = page.scope_starts[scope];
    let end = page.scope_ends[scope];
    let to_user = ctm.invert().ok_or_else(|| Error::new("the page uses a degenerate transform"))?;
    let mut edits = Vec::new();
    let mut out = b"\n".to_vec();
    if end != (ScopeEnd { ctm, clip, open: 0 }) {
        edits.push((first..first, b"q".to_vec()));
        out.extend(b"Q ".repeat(end.open + 1));
    }
    out.extend_from_slice(b"q ");
    write(&mut out, &to_user);
    out.extend_from_slice(b"Q\n");
    edits.push((last..last, out));
    Ok(edits)
}

/// Distance between the line start and the first glyph of a show operation, in text space.
fn line_offset(show: &Show) -> f32 {
    let (l, t) = (&show.line_matrix, &show.text_matrix);
    let length = l.a * l.a + l.b * l.b;
    if length == 0.0 { 0.0 } else { ((t.e - l.e) * l.a + (t.f - l.f) * l.b) / length }
}

/// Items of a show operation with some glyphs replaced by equal movement.
fn remaining_items(page: &PageModel, show: &Show, removed: &[usize]) -> Vec<ShowItem> {
    let unit = show.state.size * show.state.horizontal_scale / 1000.0;
    let vertical = show.state.font.is_some_and(|f| page.fonts[f].info.vertical);
    let unit = if vertical { show.state.size / 1000.0 } else { unit };
    let mut result: Vec<ShowItem> = Vec::new();
    let mut glyphs = show.glyphs.clone().peekable();
    for (number, item) in show.items.iter().enumerate() {
        let ShowItem::Text(text) = item else {
            result.push(item.clone());
            continue;
        };
        while let Some(g) = glyphs.next_if(|&g| page.glyphs[g].item == number) {
            let placed = &page.glyphs[g];
            if removed.contains(&g) {
                if unit != 0.0 {
                    result.push(ShowItem::Offset(-placed.advance / unit));
                }
                continue;
            }
            let bytes = &text[placed.byte..placed.byte + usize::from(placed.glyph.code_len)];
            match result.last_mut() {
                Some(ShowItem::Text(t)) => t.extend_from_slice(bytes),
                _ => result.push(ShowItem::Text(bytes.to_vec())),
            }
        }
    }
    result
}

/// Copies `range` of `data`, replacing the given sub-ranges (sorted, not overlapping).
fn splice(data: &[u8], range: Range<usize>, edits: &[(Range<usize>, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(range.len() + edits.iter().map(|e| e.1.len() + 2).sum::<usize>());
    let mut at = range.start;
    for (r, new) in edits {
        out.extend_from_slice(&data[at..r.start]);
        // Neighbouring operators must not grow together.
        if !new.is_empty() {
            out.push(b' ');
            out.extend_from_slice(new);
            out.push(b' ');
        }
        at = r.end;
    }
    out.extend_from_slice(&data[at..range.end]);
    out
}

// ---- resources ----

/// Resources used by a scope, for reading.
pub(super) fn scope_resources<'d>(doc: &'d Document, page: &PageModel, scope: usize) -> Result<Obj<'d>> {
    let missing = || Error::new("resources are missing");
    match &page.scopes[scope].kind {
        ScopeKind::Page { .. } => doc.object(page.object)?.get_inheritable("Resources").ok_or_else(missing),
        ScopeKind::Form { object, parent, .. } => match doc.object(*object)?.get("Resources") {
            Some(r) => Ok(r),
            None => scope_resources(doc, page, *parent),
        },
    }
}

/// Resources of a scope for adding entries; created when the page has none.
pub(super) fn scope_resources_for_writing<'d>(doc: &'d Document, page: &PageModel, scope: usize) -> Result<Obj<'d>> {
    if let Ok(resources) = scope_resources(doc, page, scope)
        && resources.is_dict()
    {
        return Ok(resources);
    }
    let resources = doc.new_dict()?;
    let owner = match &page.scopes[scope].kind {
        ScopeKind::Page { .. } => doc.object(page.object)?,
        ScopeKind::Form { object, .. } => doc.object(*object)?,
    };
    owner.set("Resources", &resources)?;
    owner.get("Resources").ok_or_else(|| Error::new("cannot add resources"))
}

/// Adds an object to a resource category and returns its name; an object that is already there keeps it.
pub fn add_resource(doc: &Document, resources: &Obj, category: &str, prefix: &str, object: &Obj) -> Result<String> {
    let dict = match resources.get(category).filter(|d| d.is_dict()) {
        Some(d) => d,
        None => {
            resources.set(category, &doc.new_dict()?)?;
            resources.get(category).ok_or_else(|| Error::new("cannot add a resource"))?
        }
    };
    let number = object.number();
    let entries = dict.entries();
    if let Some((name, _)) = entries.iter().find(|(_, o)| number.is_some() && o.number() == number) {
        return Ok(name.clone());
    }
    let name = (1..)
        .map(|i| format!("{prefix}{i}"))
        .find(|name| entries.iter().all(|(n, _)| n != name))
        .expect("there is always a free name");
    dict.set(&name, object)?;
    Ok(name)
}

/// Transform from text space to page space for text that starts at `origin` and looks like `like`.
pub fn placed_like(show: &Show, origin: Point) -> Matrix {
    let m = show.text_matrix.then(&show.state.ctm);
    Matrix::new(m.a, m.b, m.c, m.d, origin.x, origin.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short() {
        let show = |v: f32, d: usize| {
            let mut out = Vec::new();
            number(&mut out, v, d);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(show(12.0, 4), "12");
        assert_eq!(show(-0.50000, 4), "-0.5");
        assert_eq!(show(-0.00001, 4), "0");
        assert_eq!(show(100.0, 0), "100");
    }

    #[test]
    fn arrays_merge_offsets_and_escape_text() {
        let items = [
            ShowItem::Offset(10.0),
            ShowItem::Offset(-30.0),
            ShowItem::Text(b"a(b\\".to_vec()),
            ShowItem::Text(Vec::new()),
            ShowItem::Offset(5.5),
        ];
        let mut out = Vec::new();
        show_array(&mut out, &items, false);
        assert_eq!(out, b"[-20(a\\(b\\\\)5.5] TJ");
        out.clear();
        show_array(&mut out, &[ShowItem::Text(vec![1, 0xAB])], true);
        assert_eq!(out, b"[<01AB>] TJ");
    }

    #[test]
    fn splice_keeps_untouched_bytes() {
        let data = b"one two three four";
        let edits = vec![(4..7, b"2".to_vec()), (14..18, Vec::new())];
        assert_eq!(splice(data, 0..18, &edits), b"one  2  three ");
        assert_eq!(splice(data, 4..13, &edits[..1]), b" 2  three");
    }
}
