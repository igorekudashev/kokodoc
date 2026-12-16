//! Lay out labels once. Rendering, selection and search use identical glyph positions.
use super::{Font, rotate};
use crate::objects::TextLine as EditLine;
use kokodoc_mupdf::{
    Char, Drawing, FontFile, Matrix, PageText, Point, PositionedGlyph, Quad, Rect, Result, TextLine,
    sysfont::system_fonts,
};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Fonts {
    faces: HashMap<(String, bool, bool), usize>,
    files: Vec<Arc<FontFile>>,
    widths: HashMap<(usize, char), (u32, f32)>,
}
impl Fonts {
    fn face(&mut self, style: &Font) -> Option<usize> {
        let key = (style.name.clone(), style.bold, style.italic);
        if let Some(&i) = self.faces.get(&key) {
            return Some(i);
        }
        let fonts = system_fonts();
        let f = fonts
            .find_in_family(&style.name, style.bold, style.italic)
            .or_else(|| fonts.find(&style.name, style.bold, style.italic))
            .or_else(|| fonts.find_in_family("Arial", style.bold, style.italic))?;
        let file = FontFile::open(&f.path, f.index).ok()?;
        let i = self.files.len();
        self.files.push(Arc::new(file));
        self.faces.insert(key, i);
        Some(i)
    }
}

#[derive(Clone, Default)]
pub(super) struct Label {
    pub text: String,
    pub font: Font,
    // Start character, in document order.
    pub spans: Vec<(usize, Font)>,
    pub center: Point,
    pub size: Point,
    pub margins: [f32; 4],
    pub align: u8,
    pub vertical: u8,
    pub angle: f32,
    pub spacing: f32,
    pub background: u32,
}

struct Run {
    file: Arc<FontFile>,
    matrix: Matrix,
    color: u32,
    glyphs: Vec<PositionedGlyph>,
}
pub(super) struct Layout {
    runs: Vec<Run>,
    pub text: PageText,
    pub bounds: Rect,
}
impl Default for Layout {
    fn default() -> Self {
        Self { runs: Vec::new(), text: PageText::default(), bounds: Rect::EMPTY }
    }
}

impl Layout {
    pub fn draw(&self, d: &mut Drawing, background: u32) -> Result<()> {
        if background != 0 && !self.bounds.is_empty() {
            d.path(&Quad::from_rect(&self.bounds.expand(1.)).corners(), background, 0, 0., false)?;
        }
        for r in &self.runs {
            d.text(&r.file, &r.matrix, r.color, &r.glyphs)?;
        }
        Ok(())
    }
}

struct Letter {
    c: char,
    file: usize,
    gid: u32,
    size: f32,
    color: u32,
    width: f32,
}
/// Match unchanged ends by character, never by byte. Formatting on either side of an
/// insertion stays with the old text, and the inserted characters adopt the surrounding run.
pub(super) fn shifted(before: &str, after: &str) -> impl Fn(usize) -> usize + use<> {
    let prefix = before.chars().zip(after.chars()).take_while(|(a, b)| a == b).count();
    let old_len = before.chars().count();
    let new_len = after.chars().count();
    let tail = before
        .chars()
        .rev()
        .zip(after.chars().rev())
        .take(old_len.min(new_len) - prefix)
        .take_while(|(a, b)| a == b)
        .count();
    move |at| {
        if at <= prefix {
            at
        } else if at < old_len - tail {
            new_len - tail
        } else {
            new_len - (old_len - at.min(old_len))
        }
    }
}

impl Label {
    pub fn replace(&mut self, text: String) {
        let after = text.replace("\r\n", "\n").replace('\r', "\n");
        let adjust = shifted(&self.text, &after);
        for (start, _) in &mut self.spans {
            *start = adjust(*start);
        }
        self.text = after;
    }

    pub fn layout(&self, local: Matrix, id: u32, fonts: &mut Fonts, mut editing: Option<&mut Vec<EditLine>>) -> Layout {
        let mut out = Layout::default();
        if self.text.is_empty() && editing.is_none() {
            return out;
        }
        let Some(mut file) = fonts.face(&self.font) else { return out };
        let mut style = &self.font;
        let mut styles = self.spans.iter().peekable();
        let mut letters = Vec::with_capacity(self.text.len());
        for (i, c) in self.text.chars().enumerate() {
            while let Some((_, span)) = styles.next_if(|(at, _)| *at <= i) {
                style = span;
                file = fonts.face(style).unwrap_or(file);
            }
            let display = if c.is_whitespace() { ' ' } else { c };
            let (gid, advance) = *fonts
                .widths
                .entry((file, display))
                .or_insert_with(|| fonts.files[file].glyph(display).unwrap_or((0, 0.55)));
            let width = advance * style.size * if c == '\t' { 4. } else { 1. };
            letters.push(Letter { c, file, gid, width, size: style.size, color: style.color });
        }
        let [left, top, right, bottom] = self.margins;
        let width = (self.size.x - left - right).max(1.);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut height = 0.;
        // A trailing hard break creates a real empty line, including a place for the caret.
        loop {
            let (mut stop, mut split, mut used) = (start, start, 0.);
            while let Some(g) = letters.get(stop) {
                if g.c == '\n' {
                    break;
                }
                if stop > start && used + g.width > width && !g.c.is_whitespace() {
                    if split > start {
                        stop = split;
                    }
                    break;
                }
                used += g.width;
                stop += 1;
                if g.c.is_whitespace() || g.c == '-' {
                    split = stop
                }
            }
            let row = &letters[start..stop];
            let size = row.iter().map(|g| g.size).reduce(f32::max).unwrap_or(self.font.size);
            let line_height = if self.spacing > 0. { self.spacing } else { size * self.spacing.abs().max(1.) };
            let next = stop + usize::from(letters.get(stop).is_some_and(|g| g.c == '\n'));
            lines.push((start..next, row, height + line_height * 0.5 + size * 0.31, size));
            height += line_height;
            if stop == letters.len() {
                break;
            }
            start = next;
        }
        let offset = |align: u8, extra: f32| match align {
            0 => 0.,
            2 => extra,
            _ => extra * 0.5,
        };
        let y = top + offset(self.vertical, self.size.y - top - bottom - height);
        let frame = Matrix::new(1., 0., 0., -1., -self.size.x * 0.5, self.size.y * 0.5)
            .then(&rotate(self.angle))
            .then(&Matrix::translate(self.center.x, self.center.y))
            .then(&local);
        for (chars, row, baseline, size) in lines {
            let used = row.iter().map(|g| g.width).sum::<f32>();
            let mut x = left + offset(self.align, width - used);
            let first = out.text.chars.len();
            let base = y + baseline;
            if let Some(lines) = editing.as_deref_mut() {
                // Both the preview and the saved text use this baseline, including rotation
                // and the actual advances of each style run. A hard break has zero width.
                let mut edges = Vec::with_capacity(chars.len() + 1);
                edges.push(0.);
                let mut advance = 0.;
                for g in row {
                    advance += g.width;
                    edges.push(advance);
                }
                edges.resize(chars.len() + 1, advance);
                lines.push(EditLine {
                    chars,
                    origin: frame.apply(Point::new(x, base)),
                    dir: Point::new(frame.a, frame.b),
                    edges,
                    ascent: size * 0.85,
                    descent: -size * 0.25,
                });
            }
            let mut bbox = Rect::EMPTY;
            let mut last = None;
            for g in row {
                let key = (g.file, g.size, g.color);
                if last != Some(key) {
                    let matrix = Matrix::scale(g.size, -g.size).then(&frame);
                    out.runs.push(Run {
                        file: fonts.files[g.file].clone(),
                        matrix,
                        color: g.color,
                        glyphs: Vec::new(),
                    });
                    last = Some(key);
                }
                let at = frame.apply(Point::new(x, base));
                out.runs.last_mut().unwrap().glyphs.push(PositionedGlyph { at, gid: g.gid, unicode: g.c as u32 });
                let quad = Quad::from_rect(&Rect::new(x, base - size * 0.85, x + g.width, base + size * 0.25))
                    .transform(&frame);
                bbox = bbox.union(&quad.bounds());
                out.text.chars.push(Char { c: g.c, quad });
                x += g.width;
            }
            if !row.is_empty() {
                out.text.lines.push(TextLine {
                    first,
                    count: row.len(),
                    block: id,
                    dir: Point::new(frame.a, frame.b),
                    bbox,
                });
                out.bounds = out.bounds.union(&bbox);
            }
        }
        out
    }
}
