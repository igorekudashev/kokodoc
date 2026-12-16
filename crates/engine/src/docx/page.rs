//! Drawing, text selection and editing share the same advances and baseline positions.
use super::{
    Image, Paragraph, Run, Style,
    layout::{Page, Piece, Row, advance},
};
use crate::{
    objects::{Grouping, PageObjects, Picture, Shape, SourceLine, Text, TextLine, unit_quad},
    pages::PageId,
    session::{PageDetails, PageLink},
};
use kokodoc_mupdf::{Char, DisplayList, Drawing, Matrix, Point, PositionedGlyph, Quad, Rect, Result};
use std::ops::Range;

pub(super) fn token(id: usize, row: usize) -> usize {
    (id << 32) | row
}

impl Row {
    pub fn content(&self, p: &Paragraph) -> Range<usize> {
        let s = &p.text[self.bytes.clone()];
        self.bytes.start..self.bytes.start + s.trim_end_matches(['\n', '\x0c']).len()
    }
    pub(super) fn visit<'a>(&self, p: &'a Paragraph, mut visit: impl FnMut(&'a Run, char, f32, f32)) {
        let range = self.content(p);
        let start = p.runs.partition_point(|r| r.bytes.end <= range.start);
        let mut x = 0.;
        for r in p.runs[start..].iter().take_while(|r| r.bytes.start < range.end) {
            for c in p.text[r.bytes.start.max(range.start)..r.bytes.end.min(range.end)].chars() {
                let (_, w) = r.style.font.glyph(c);
                let next = x + advance(c, r.style.size * w, x) + if c == ' ' { self.extra } else { 0. };
                visit(r, c, x, next);
                x = next;
            }
        }
    }

    fn draw(&self, d: &mut Drawing, p: &Paragraph, base: Point) -> Result<()> {
        let mut glyphs = Vec::new();
        let mut x = 0.;
        for r in p.runs[p.runs.partition_point(|r| r.bytes.end <= self.bytes.start)..]
            .iter()
            .take_while(|r| r.bytes.start < self.bytes.end)
        {
            let from = x;
            glyphs.clear();
            for c in p.text[r.bytes.start.max(self.bytes.start)..r.bytes.end.min(self.bytes.end)].chars() {
                let (gid, w) = r.style.font.glyph(c);
                if !c.is_whitespace() && !matches!(c, '\u{ad}' | '\u{200b}') {
                    glyphs.push(PositionedGlyph { at: Point::new(base.x + x, base.y), gid, unicode: c as u32 });
                }
                x += advance(c, w * r.style.size, x) + if c == ' ' { self.extra } else { 0. };
            }
            paint(d, &r.style, &glyphs, base, from, x)?;
        }
        Ok(())
    }
}

fn paint(d: &mut Drawing, style: &Style, glyphs: &[PositionedGlyph], base: Point, left: f32, right: f32) -> Result<()> {
    let size = style.size;
    let [r, g, b] = style.color;
    let color = u32::from_be_bytes([255, r, g, b]);
    let (a, b) = (base.x + left, base.x + right);
    if style.highlight != 0 {
        let q = Quad::from_rect(&Rect::new(a, base.y - 0.9 * size, b, base.y + 0.22 * size));
        d.path(&q.corners(), style.highlight, 0, 0., false)?;
    }
    if !glyphs.is_empty() {
        d.text(&style.font.file, &Matrix::scale(size, -size), color, glyphs)?;
    }
    for (on, offset) in [(style.underline, 0.12), (style.strike, -0.3)] {
        if on {
            let y = base.y + offset * size;
            d.path(&[Point::new(a, y), Point::new(b, y)], 0, color, size / 18., false)?;
        }
    }
    Ok(())
}

impl Piece {
    pub fn range(&self) -> Range<usize> {
        let rows = &self.p.rows[self.rows.clone()];
        let first = rows.first().unwrap();
        let last = rows.last().unwrap();
        first.bytes.start..last.content(&self.p).end
    }

    pub fn shape(&self) -> Shape {
        let p = &self.p;
        let f = &p.format;
        let row = &p.rows[self.rows.start];
        Shape {
            align: f.align,
            left: f.left - row.x,
            right: p.column() - f.right - row.x,
            wraps: true,
            pitch: row.height,
            offset: Point::default(),
        }
    }

    pub fn text(&self) -> Text {
        let p = &self.p;
        let mut t = Text {
            quad: Quad::default(),
            chars: Vec::new(),
            looks_of: Vec::new(),
            looks: Vec::new(),
            lines: Vec::new(),
            source: Vec::new(),
            shape: self.shape(),
            order: 1,
        };
        let mut bounds = Rect::EMPTY;
        let mut styles: Vec<&Style> = Vec::new();
        for (i, row, base) in self.lines() {
            if row.inline.is_some() {
                continue;
            }
            let start = t.chars.len();
            let mut edges = vec![0.];
            let mut previous = None;
            row.visit(p, |run, c, _, end| {
                let look = if let Some((slot, index)) = previous
                    && slot == run.bytes.start
                {
                    index
                } else {
                    let ix = styles.iter().position(|s| **s == run.style).unwrap_or_else(|| {
                        styles.push(&run.style);
                        t.looks.push(run.style.look());
                        t.looks.len() - 1
                    });
                    previous = Some((run.bytes.start, ix));
                    ix
                };
                t.looks_of.push(look);
                t.chars.push(c);
                edges.push(end);
            });
            let count = t.chars.len() - start;
            if i + 1 < self.rows.end && p.text[row.bytes.clone()].ends_with('\n') {
                t.chars.push('\n');
                if t.looks.is_empty() {
                    t.looks.push(p.base.look());
                    styles.push(&p.base);
                }
                t.looks_of.push(t.looks_of.last().copied().unwrap_or(0));
                edges.push(*edges.last().unwrap());
            }
            let line = TextLine {
                chars: start..t.chars.len(),
                origin: base,
                dir: Point::new(1., 0.),
                edges,
                ascent: 0.87 * row.size,
                descent: -0.23 * row.size,
            };
            bounds = bounds.union(&line.quad(0., line.edges.last().copied().unwrap_or(0.).max(1.)).bounds());
            t.source.push(SourceLine::flowing(token(p.id, i), p.scope, &line, count));
            t.lines.push(line);
        }
        t.quad = Quad::from_rect(&bounds);
        t
    }
}

pub(super) struct Placed<'a> {
    pub id: usize,
    pub index: usize,
    pub pic: &'a Image,
    pub matrix: Matrix,
}

#[derive(Default, Clone)]
pub(super) struct Omit {
    pub rows: Vec<usize>,
    pub picture: Option<(usize, usize)>,
}

impl Page {
    pub(super) fn groups(&self, g: Grouping) -> Vec<Piece> {
        let mut groups = Vec::new();
        for piece in self.pieces.iter().filter(|v| v.p.id != usize::MAX) {
            let mut top = piece.at.y;
            let mut start = piece.rows.start;
            for i in piece.rows.clone() {
                let row = &piece.p.rows[i];
                let end = if row.inline.is_some() { i } else { i + 1 };
                if row.inline.is_some() || g == Grouping::Lines || end == piece.rows.end {
                    if start < end {
                        let group = Piece { p: piece.p.clone(), rows: start..end, at: Point::new(piece.at.x, top) };
                        if !group.range().is_empty() {
                            groups.push(group);
                        }
                    }
                    top += piece.p.rows[start..=i].iter().map(|r| r.height).sum::<f32>();
                    start = i + 1;
                }
            }
        }
        groups
    }

    pub(super) fn pictures(&self) -> Vec<Placed<'_>> {
        let mut items = Vec::new();
        for piece in &self.pieces {
            for (index, pic) in piece.p.images.iter().enumerate() {
                let matrix = if pic.inline {
                    let Some((_, row, base)) = piece.lines().find(|(_, r, _)| r.inline == Some(index)) else {
                        continue;
                    };
                    pic.matrix.then(&Matrix::translate(base.x, base.y - row.baseline))
                } else {
                    let at = pic.position(&piece.p);
                    if piece.p.rows[piece.rows.start].bytes.start > at
                        || (piece.rows.end < piece.p.rows.len() && piece.p.rows[piece.rows.end].bytes.start <= at)
                    {
                        continue;
                    }
                    pic.matrix
                };
                items.push(Placed { id: piece.p.id, index, pic, matrix });
            }
        }
        // A new picture may be anchored before existing inline drawings. The
        // shared editor selects the last picture after Notice::PictureAdded.
        items.sort_by_key(|i| (i.pic.slot.is_none(), i.pic.id));
        items
    }

    pub fn objects(&self, grouping: Grouping) -> PageObjects {
        let pictures = self
            .pictures()
            .into_iter()
            .filter(|i| i.id != usize::MAX)
            .enumerate()
            .map(|(i, img)| Picture {
                matrix: img.matrix,
                visible: unit_quad(&img.matrix).bounds(),
                order: if img.pic.behind { 0 } else { i + 2 },
            })
            .collect();
        PageObjects { pictures, texts: self.groups(grouping).iter().map(Piece::text).collect() }
    }

    pub fn plain(&self) -> String {
        let mut out = String::new();
        for piece in &self.pieces {
            for r in &piece.p.rows[piece.rows.clone()] {
                let s = &piece.p.text[r.content(&piece.p)];
                if !s.is_empty() {
                    out.push_str(s);
                    out.push('\n');
                }
            }
        }
        out
    }

    pub fn details(&self, targets: &std::collections::HashMap<String, (PageId, f32)>) -> PageDetails {
        let mut d = PageDetails::default();
        for (block, piece) in self.pieces.iter().enumerate() {
            for (_, row, base) in piece.lines() {
                let first = d.text.chars.len();
                let mut bbox = Rect::EMPTY;
                row.visit(&piece.p, |r, c, x, end| {
                    let rect = Rect::new(base.x + x, base.y - row.size * 0.87, base.x + end, base.y + row.size * 0.23);
                    let quad = Quad::from_rect(&rect);
                    d.text.chars.push(Char { c, quad });
                    bbox = bbox.union(&rect);
                    if let Some(link) = &r.link {
                        if let Some(last) = d.links.last_mut()
                            && last.uri == **link
                            && last.rect.y0 == rect.y0
                            && last.rect.x1 == rect.x0
                        {
                            last.rect = last.rect.union(&rect)
                        } else {
                            d.links.push(PageLink { rect, target: None, uri: link.to_string() });
                        }
                    }
                });
                let count = d.text.chars.len() - first;
                if count > 0 {
                    d.text.lines.push(kokodoc_mupdf::TextLine {
                        first,
                        count,
                        block: block as u32,
                        dir: Point::new(1., 0.),
                        bbox,
                    });
                }
            }
        }
        d.links.retain_mut(|link| {
            if !link.uri.starts_with('#') {
                return true;
            }
            link.target = targets.get(&link.uri).copied();
            link.uri.clear();
            link.target.is_some()
        });
        d
    }

    pub(super) fn list(&self, omit: &Omit, transparent: bool) -> Result<DisplayList> {
        let mut d = Drawing::new()?;
        for (rect, fill, line) in &self.cells {
            let [a, b, c, e] = Quad::from_rect(rect).corners();
            d.path(&[a, b, c, e, a], *fill, *line, 0.55, false)?;
        }
        let pictures = self.pictures();
        let images = |d: &mut Drawing, behind| -> Result<()> {
            for p in &pictures {
                if p.pic.behind == behind
                    && omit.picture != Some((p.id, p.index))
                    && p.pic.media.draw(d, &p.matrix).is_err()
                {
                    let [a, b, c, e] = unit_quad(&p.matrix).corners();
                    d.path(&[a, b, c, e, a, c], 0, 0xffbbbbbb, 0.7, false)?;
                }
            }
            Ok(())
        };
        images(&mut d, true)?;
        for piece in &self.pieces {
            for (i, row, base) in piece.lines() {
                if i == 0 && !piece.p.label.is_empty() {
                    let s = &piece.p.base;
                    let mut x = base.x - 6.;
                    let mut glyphs = Vec::new();
                    for c in piece.p.label.chars().rev() {
                        let (gid, w) = s.font.glyph(c);
                        x -= w * s.size;
                        glyphs.push(PositionedGlyph { at: Point::new(x, base.y), gid, unicode: c as u32 });
                    }
                    paint(&mut d, s, &glyphs, base, x - base.x, -6.)?;
                }
                if !omit.rows.contains(&token(piece.p.id, i)) {
                    row.draw(&mut d, &piece.p, base)?;
                }
            }
        }
        images(&mut d, false)?;
        d.finish(transparent)
    }
}
