//! Groups glyphs into lines of text as a reader sees them.
//!
//! A PDF stores glyphs at coordinates in any order, often without spaces. Lines are rebuilt from
//! geometry: glyphs on a common baseline that follow each other without a large gap. Superscripts and
//! subscripts join the line they belong to, and text drawn twice for a bold look counts once.

use std::collections::BTreeMap;

use kokodoc_mupdf::{Point, Quad, Rect};

use super::model::PageModel;

/// Gaps in fractions of the font size.
const SPACE_GAP: f32 = 0.16;
const LINE_GAP: f32 = 1.0;
/// How far a glyph may step back (kerning, italic overhang) and still continue the line.
const BACK_STEP: f32 = 0.4;
const BASELINE_TOLERANCE: f32 = 0.12;

#[derive(Clone, Debug, PartialEq)]
pub struct LineGlyph {
    /// Index into [`PageModel::glyphs`].
    pub glyph: usize,
    /// Position along the baseline from [`Line::origin`], in page units.
    pub x: f32,
    /// Visible width without character and word spacing.
    pub width: f32,
    /// Distance above the baseline: superscripts are positive.
    pub dy: f32,
    /// Copies of the glyph drawn at almost the same place.
    pub shadows: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineChar {
    pub c: char,
    /// Index into [`Line::glyphs`]; `None` for a space that exists only as a gap.
    pub glyph: Option<usize>,
    /// Ligatures stand for several characters: number of this one and their count.
    pub part: (u8, u8),
    /// Left and right edge along the baseline.
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub scope: usize,
    /// Start of the baseline in page space.
    pub origin: Point,
    /// Unit vector of the writing direction.
    pub dir: Point,
    /// Largest font size in page units.
    pub size: f32,
    pub glyphs: Vec<LineGlyph>,
    pub chars: Vec<LineChar>,
    /// Extent above and below the baseline in page units; `descent` is negative.
    pub ascent: f32,
    pub descent: f32,
    /// Invisible text: the recognised layer of a scanned page.
    pub hidden: bool,
}

impl Line {
    pub fn text(&self) -> String {
        self.chars.iter().map(|c| c.c).collect()
    }

    pub fn width(&self) -> f32 {
        self.glyphs.last().map_or(0.0, |g| g.x + g.width)
    }

    /// Right edge without spaces at the end, which hang over the edge of their column.
    pub fn visible_width(&self) -> f32 {
        self.chars.iter().rev().find(|c| !c.c.is_whitespace()).map_or(0.0, |c| c.x1)
    }

    /// Point on the page at `x` along the baseline and `y` above it.
    pub fn at(&self, x: f32, y: f32) -> Point {
        Point::new(self.origin.x + self.dir.x * x - self.dir.y * y, self.origin.y + self.dir.y * x + self.dir.x * y)
    }

    /// Inverse of [`Line::at`].
    pub fn to_local(&self, p: Point) -> Point {
        let (dx, dy) = (p.x - self.origin.x, p.y - self.origin.y);
        Point::new(dx * self.dir.x + dy * self.dir.y, dy * self.dir.x - dx * self.dir.y)
    }

    /// Box around a part of the line, between two positions along the baseline.
    pub fn quad(&self, x0: f32, x1: f32) -> Quad {
        Quad {
            ul: self.at(x0, self.ascent),
            ur: self.at(x1, self.ascent),
            ll: self.at(x0, self.descent),
            lr: self.at(x1, self.descent),
        }
    }

    pub fn bounds(&self) -> Rect {
        self.quad(0.0, self.width()).bounds()
    }
}

/// A glyph in coordinates along and across its baseline.
struct Item {
    glyph: usize,
    u: f32,
    v: f32,
    width: f32,
    size: f32,
    ascent: f32,
    descent: f32,
    blank: bool,
}

struct Segment {
    items: Vec<(Item, Vec<usize>)>,
    size: f32,
    v: f32,
}

impl Segment {
    fn start(&self) -> f32 {
        self.items[0].0.u
    }
    fn end(&self) -> f32 {
        self.items.last().map_or(0.0, |(i, _)| i.u + i.width)
    }
    fn is_blank(&self) -> bool {
        self.items.iter().all(|(i, _)| i.blank)
    }
}

/// Spaces, zero-width characters and other things that leave no mark on the page.
pub fn is_blank(page: &PageModel, glyph: usize) -> bool {
    let invisible = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{feff}');
    page.glyphs[glyph].glyph.text().all(invisible)
}

/// Rebuilds the lines of a page, from top to bottom.
pub fn find_lines(page: &PageModel) -> Vec<Line> {
    // Text of different streams or directions never forms one line.
    let mut groups: BTreeMap<(usize, bool, i32), Vec<Item>> = BTreeMap::new();
    for (index, g) in page.glyphs.iter().enumerate() {
        let show = &page.shows[g.show];
        let Some(font) = page.font_of(&show.state) else { continue };
        if font.info.vertical {
            continue;
        }
        let m = show.glyph_matrix(g.x);
        let along = m.apply_vector(Point::new(1.0, 0.0));
        let size = m.det().abs() / along.x.hypot(along.y);
        if !(size.is_finite() && size > 0.01) {
            continue;
        }
        let degrees = along.y.atan2(along.x).to_degrees().round() as i32;
        let degrees = if degrees == -180 { 180 } else { degrees };
        let (sin, cos) = (degrees as f32).to_radians().sin_cos();
        let (ascent, descent) = super::interp::line_metrics(&font.info);
        groups.entry((show.scope, show.state.render_mode == 3, degrees)).or_default().push(Item {
            glyph: index,
            u: g.origin.x * cos + g.origin.y * sin,
            v: g.origin.y * cos - g.origin.x * sin,
            width: g.glyph.width * along.x.hypot(along.y),
            size,
            ascent: ascent * size,
            descent: descent * size,
            blank: is_blank(page, index),
        });
    }

    let mut lines = Vec::new();
    for ((scope, hidden, degrees), items) in groups {
        let (sin, cos) = (degrees as f32).to_radians().sin_cos();
        let mut segments = split_into_segments(page, items);
        attach_scripts(&mut segments);
        segments.retain(|s| !s.is_blank());
        for segment in segments {
            lines.push(build_line(page, scope, hidden, Point::new(cos, sin), segment));
        }
    }
    // Reading order for upright text: from top to bottom, then from left to right.
    lines.sort_by(|a, b| b.origin.y.total_cmp(&a.origin.y).then(a.origin.x.total_cmp(&b.origin.x)));
    lines
}

fn split_into_segments(page: &PageModel, mut items: Vec<Item>) -> Vec<Segment> {
    items.sort_by(|a, b| a.v.total_cmp(&b.v));
    let mut segments = Vec::new();
    let mut row: Vec<Item> = Vec::new();
    let mut flush = |row: &mut Vec<Item>| {
        let mut items = std::mem::take(row);
        // A stable sort keeps the drawing order of glyphs at the same position.
        items.sort_by(|a, b| a.u.total_cmp(&b.u));
        segments.extend(split_row(page, items));
    };
    for item in items {
        if row.last().is_some_and(|last| item.v - last.v > BASELINE_TOLERANCE * item.size.min(last.size)) {
            flush(&mut row);
        }
        row.push(item);
    }
    flush(&mut row);
    segments
}

/// Splits glyphs on one baseline, sorted from left to right, at large gaps and overlaps.
fn split_row(page: &PageModel, items: Vec<Item>) -> Vec<Segment> {
    let mut open: Vec<Segment> = Vec::new();
    let mut done: Vec<Segment> = Vec::new();
    'items: for item in items {
        // Segments far to the left cannot grow any more: keep the list of candidates short.
        done.extend(open.extract_if(.., |s| item.u - s.end() > 2.0 * LINE_GAP * item.size.max(s.size)));
        // The same character almost at the same place is a copy that makes the text look bold.
        for segment in &mut open {
            for (other, shadows) in segment.items.iter_mut().rev().take(4) {
                if (other.u - item.u).abs() < 0.12 * item.size
                    && (other.size - item.size).abs() < 0.05 * item.size
                    && page.glyphs[other.glyph].glyph.unicode == page.glyphs[item.glyph].glyph.unicode
                    && page.glyphs[other.glyph].show != page.glyphs[item.glyph].show
                {
                    shadows.push(item.glyph);
                    continue 'items;
                }
            }
        }
        // A stray space under the letters of another string does not belong to the text.
        if item.blank && open.iter().any(|s| item.u >= s.start() && s.end() - item.u > 0.5 * item.width.max(0.1)) {
            continue;
        }
        let best = open
            .iter_mut()
            .filter_map(|s| {
                let gap = (item.u - s.end()) / item.size.max(s.size);
                let continues = (-BACK_STEP..LINE_GAP).contains(&gap) || (item.blank && gap < LINE_GAP && gap > -1.0);
                continues.then_some((gap.abs(), s))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        match best {
            Some((_, segment)) => {
                segment.size = segment.size.max(item.size);
                segment.items.push((item, Vec::new()));
            }
            None => open.push(Segment { size: item.size, v: item.v, items: vec![(item, Vec::new())] }),
        }
    }
    done.extend(open);
    done
}

/// Joins superscripts and subscripts with the line next to them. Segments are sorted by baseline.
fn attach_scripts(segments: &mut Vec<Segment>) {
    let reach = 0.65 * segments.iter().fold(0.0f32, |m, s| m.max(s.size));
    let mut hosts: Vec<Option<usize>> = vec![None; segments.len()];
    for (i, small) in segments.iter().enumerate() {
        let near = |j: &usize| (segments[*j].v - small.v).abs() <= reach;
        let below = (0..i).rev().take_while(near);
        let above = (i + 1..segments.len()).take_while(near);
        hosts[i] = below.chain(above).find(|&j| is_script_of(small, &segments[j]));
    }
    for i in 0..segments.len() {
        let Some(mut host) = hosts[i] else { continue };
        // A script of a script goes to the outermost line; sizes shrink, so there are no cycles.
        while let Some(outer) = hosts[host] {
            host = outer;
        }
        let items = std::mem::take(&mut segments[i].items);
        segments[host].items.extend(items);
        segments[host].items.sort_by(|a, b| a.0.u.total_cmp(&b.0.u));
    }
    segments.retain(|s| !s.items.is_empty());
}

fn is_script_of(small: &Segment, line: &Segment) -> bool {
    let unit = line.size;
    let shift = (small.v - line.v).abs();
    if small.size > 0.85 * unit || !(0.08 * unit..0.65 * unit).contains(&shift) || line.is_blank() {
        return false;
    }
    // It has to fit between two glyphs of the line or right after its end.
    let (start, end) = (small.start(), small.end());
    let before = line.items.iter().rposition(|(g, _)| !g.blank && g.u + g.width <= start + 0.15 * unit);
    let Some(before) = before else { return false };
    let left = line.items[before].0.u + line.items[before].0.width;
    let right = line.items[before + 1..].iter().find(|(g, _)| !g.blank).map_or(f32::INFINITY, |(g, _)| g.u);
    start - left < 0.35 * unit && end <= right + 0.15 * unit
}

/// Usual distance between letters: zero for normal text, larger for text set with letter spacing.
fn letter_gap(segment: &Segment) -> f32 {
    let mut gaps: Vec<f32> = segment
        .items
        .windows(2)
        .filter(|w| !w[0].0.blank && !w[1].0.blank)
        .map(|w| w[1].0.u - w[0].0.u - w[0].0.width)
        .collect();
    if gaps.len() < 4 {
        return 0.0;
    }
    gaps.sort_by(f32::total_cmp);
    gaps[gaps.len() / 4].max(0.0)
}

fn build_line(page: &PageModel, scope: usize, hidden: bool, dir: Point, segment: Segment) -> Line {
    let (u0, v) = (segment.start(), segment.v);
    let mut line = Line {
        scope,
        origin: Point::new(u0 * dir.x - v * dir.y, u0 * dir.y + v * dir.x),
        dir,
        size: segment.size,
        glyphs: Vec::with_capacity(segment.items.len()),
        chars: Vec::with_capacity(segment.items.len() + 8),
        ascent: 0.0,
        descent: 0.0,
        hidden,
    };
    let space_gap = letter_gap(&segment) + SPACE_GAP * segment.size;
    let mut previous: Option<(f32, bool)> = None;
    for (item, shadows) in segment.items {
        let x = item.u - u0;
        let dy = item.v - v;
        line.ascent = line.ascent.max(item.ascent + dy);
        line.descent = line.descent.min(item.descent + dy);
        if let Some((end, blank)) = previous
            && x - end > space_gap
            && !blank
            && !item.blank
        {
            line.chars.push(LineChar { c: ' ', glyph: None, part: (0, 1), x0: end, x1: x });
        }
        let index = line.glyphs.len();
        let text: Vec<char> = page.glyphs[item.glyph].glyph.text().collect();
        let count = text.len().max(1);
        for (i, &c) in text.iter().enumerate() {
            // Control characters would break the text field of the editor.
            let c = if c.is_control() { ' ' } else { c };
            let edge = |i: usize| x + item.width * i as f32 / count as f32;
            line.chars.push(LineChar {
                c,
                glyph: Some(index),
                part: (i as u8, count as u8),
                x0: edge(i),
                x1: edge(i + 1),
            });
        }
        previous = Some((x + item.width, item.blank));
        line.glyphs.push(LineGlyph { glyph: item.glyph, x, width: item.width, dy, shadows });
    }
    line
}
