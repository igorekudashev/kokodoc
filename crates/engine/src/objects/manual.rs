//! An explicit selection of rows overrides paragraph detection without changing any unselected glyphs.
//! Both the UI and the document thread derive column geometry from the same original PDF coordinates.

use std::collections::{HashMap, HashSet};

use super::{Align, PageKey, PageModel, PageObjects, Point, Shape, Text, TextBlock, TextTarget, find_lines};
use crate::content::{Line, blocks::manual_space};

/// A line in one snapshot of PageObjects. A recognised paragraph can be selected in part.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LineId {
    pub text: usize,
    pub line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinError {
    Missing,
    DifferentScope,
    DifferentDirection,
    SameBaseline,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceLine {
    glyph: usize,
    count: usize,
    scope: usize,
    origin: Point,
    dir: Point,
    width: f32,
    size: f32,
}

impl SourceLine {
    /// Word stores explicit rows. Match the y-up coordinates used for manual grouping.
    pub(crate) fn flowing(glyph: usize, scope: usize, line: &super::TextLine, count: usize) -> Self {
        Self {
            glyph,
            scope,
            count,
            origin: Point::new(line.origin.x, -line.origin.y),
            dir: Point::new(1., 0.),
            width: line.edges.last().copied().unwrap_or_default(),
            size: line.ascent - line.descent,
        }
    }

    pub(super) fn of(line: &Line) -> Self {
        Self {
            glyph: line.glyphs[0].glyph,
            count: line.chars.len(),
            scope: line.scope,
            origin: line.origin,
            dir: line.dir,
            width: line.visible_width(),
            size: line.size,
        }
    }

    fn local(self, other: Self) -> Point {
        let (x, y) = (other.origin.x - self.origin.x, other.origin.y - self.origin.y);
        Point::new(x * self.dir.x + y * self.dir.y, x * self.dir.y - y * self.dir.x)
    }
}

/// A column encloses just the selected lines. Preserve centred and right-aligned diagram labels.
fn column(rows: &[SourceLine]) -> Result<Shape, JoinError> {
    let first = *rows.first().ok_or(JoinError::Missing)?;
    if rows.iter().any(|r| r.scope != first.scope) {
        return Err(JoinError::DifferentScope);
    }
    if rows.iter().any(|r| r.dir != first.dir) {
        return Err(JoinError::DifferentDirection);
    }
    let mut left = 0.0_f32;
    let mut right = first.width;
    let mut last = 0.0;
    let near = |x: f32| x.abs() < first.size * 0.28;
    let (mut flush_left, mut flush_right, mut centred) = (true, true, true);
    for &row in &rows[1..] {
        let p = first.local(row);
        if p.y - last < 0.15 * first.size.min(row.size) {
            return Err(JoinError::SameBaseline);
        }
        last = p.y;
        left = left.min(p.x);
        right = right.max(p.x + row.width);
        flush_left &= near(p.x);
        flush_right &= near(p.x + row.width - first.width);
        centred &= near(p.x + 0.5 * (row.width - first.width));
    }
    let align = if flush_left {
        Align::Left
    } else if centred {
        Align::Center
    } else if flush_right {
        Align::Right
    } else {
        Align::Left
    };
    let wraps = rows.len() > 1;
    let pitch = if wraps { last / (rows.len() - 1) as f32 } else { first.size * crate::content::blocks::PITCH };
    Ok(Shape { left, right, pitch, align, wraps, offset: Point::default() })
}

impl PageObjects {
    /// Assemble the editor's initial text without loading or rewriting the page. Return the target
    /// together with the text so its character indices always refer to the same selection.
    pub fn join_lines(&self, key: PageKey, selection: &[LineId]) -> Result<(TextTarget, Text), JoinError> {
        let mut ids = Vec::with_capacity(selection.len());
        let mut unique = HashSet::new();
        for &id in selection {
            let row = self.texts.get(id.text).and_then(|t| t.source.get(id.line)).ok_or(JoinError::Missing)?;
            if unique.insert(row.glyph) {
                ids.push((id, *row));
            }
        }
        let first = ids.first().ok_or(JoinError::Missing)?.1;
        ids.sort_by(|(_, a), (_, b)| first.local(*a).y.total_cmp(&first.local(*b).y));
        let source: Vec<_> = ids.iter().map(|(_, r)| *r).collect();
        let shape = column(&source)?;
        let glyphs = source.iter().map(|s| s.glyph).collect();
        let mut chars = Vec::new();
        let mut lines: Vec<super::TextLine> = Vec::new();
        let mut looks = Vec::new();
        let mut looks_of = Vec::new();
        let mut order = 0;
        for (id, row) in ids {
            let text = &self.texts[id.text];
            order = order.max(text.order);
            let mut line = text.lines[id.line].clone();
            let start = line.chars.start;
            let range = start..start + row.count;
            if manual_space(chars.last().copied(), text.chars.get(start).copied())
                && let Some(previous) = lines.last_mut()
            {
                chars.push(' ');
                looks_of.push(looks_of.last().copied().unwrap_or(0));
                previous.chars.end += 1;
                previous.edges.push(previous.edges.last().copied().unwrap_or_default());
            }
            line.chars = chars.len()..chars.len() + row.count;
            line.edges.truncate(row.count + 1);
            chars.extend_from_slice(&text.chars[range.clone()]);
            for &look in &text.looks_of[range] {
                let look = &text.looks[look];
                let index = looks.iter().position(|l| l == look).unwrap_or_else(|| {
                    looks.push(look.clone());
                    looks.len() - 1
                });
                looks_of.push(index);
            }
            lines.push(line);
        }
        let anchor = &lines[0];
        let mut bounds = kokodoc_mupdf::Rect::EMPTY;
        for line in &lines {
            let p = anchor.to_local(line.origin);
            bounds.include(Point::new(p.x, p.y + line.ascent));
            bounds.include(Point::new(p.x + line.edges.last().copied().unwrap_or(0.0), p.y + line.descent));
        }
        let quad = kokodoc_mupdf::Quad {
            ul: anchor.at(bounds.x0, bounds.y1),
            ur: anchor.at(bounds.x1, bounds.y1),
            ll: anchor.at(bounds.x0, bounds.y0),
            lr: anchor.at(bounds.x1, bounds.y0),
        };
        let text = Text { chars, lines, looks, looks_of, shape, source, order, quad };
        Ok((TextTarget::Lines { key, glyphs }, text))
    }
}

impl TextBlock {
    /// Resolve on the original model, not the current preview. Never remove glyphs from another stream.
    pub(crate) fn selected(page: &PageModel, glyphs: &[usize]) -> Option<Self> {
        let mut wanted: HashMap<_, _> = glyphs.iter().map(|&g| (g, None)).collect();
        if wanted.len() != glyphs.len() || wanted.is_empty() {
            return None;
        }
        for line in find_lines(page) {
            if !line.hidden
                && let Some(slot) = wanted.get_mut(&line.glyphs.first()?.glyph)
            {
                *slot = Some(line);
            }
        }
        let lines: Vec<_> = glyphs.iter().map(|g| wanted.remove(g).flatten()).collect::<Option<_>>()?;
        let source: Vec<_> = lines.iter().map(SourceLine::of).collect();
        let shape = column(&source).ok()?;
        let mut block = Self::manual(lines);
        block.left = shape.left;
        block.right = shape.right;
        block.align = shape.align;
        block.pitch = shape.pitch;
        block.wraps = shape.wraps;
        Some(block)
    }
}
