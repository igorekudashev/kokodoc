//! Turns an edited block of text into a [`TextChange`].
//!
//! Characters that keep their look and position are not touched at all. The others are placed along the
//! baselines of the block: kept characters preserve their distance to the previous one, new characters use
//! the font's own widths. Words wrap only from the line that was changed on, and only until a line starts
//! again where an old one did; everything else stays exactly as the original program has set it.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use kokodoc_mupdf::sysfont::system_fonts;
use kokodoc_mupdf::{Document, Matrix, Point, Rect, Result};

use super::blocks::{Align, TextBlock};
use super::edit::{Run, RunFont, RunGlyph, TextChange, placed_like};
use super::fonts::{FaceId, FontBook};
use super::interp::line_metrics;
use super::lines::{Line, is_blank};
use super::model::*;

/// Look of a character.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CharStyle {
    /// Existing glyph to imitate: index into [`PageModel::glyphs`]. Without one the rest has to be given.
    pub like: Option<usize>,
    pub face: Option<FaceId>,
    /// Font size in page units.
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
}

impl CharStyle {
    pub fn like(glyph: usize) -> Self {
        Self { like: Some(glyph), ..Self::default() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewChar {
    /// `\n` starts a new line.
    pub c: char,
    /// Index into [`TextBlock::chars`] when the character was there before.
    pub keep: Option<usize>,
    pub style: CharStyle,
}

/// Shape of a block, which the user can change together with the text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Movement of everything, in page space.
    pub offset: Point,
    /// Edges of the column in block coordinates.
    pub left: f32,
    pub right: f32,
    pub indent: f32,
    pub pitch: f32,
    pub align: Align,
    pub wraps: bool,
}

impl TextBlock {
    pub fn frame(&self) -> Frame {
        Frame {
            offset: Point::new(0.0, 0.0),
            left: self.left,
            right: self.right,
            indent: self.indent,
            pitch: self.pitch,
            align: self.align,
            wraps: self.wraps,
        }
    }

    /// The characters as they are.
    pub fn unchanged(&self) -> Vec<NewChar> {
        let char = |i: usize| NewChar { c: self.chars[i].c, keep: Some(i), style: CharStyle::like(self.glyph_near(i)) };
        (0..self.chars.len()).map(char).collect()
    }

    /// Builds the characters of the edited block from plain text: the common beginning and end are kept, what
    /// is between them is new and looks like its left neighbour.
    pub fn diff(&self, text: &str) -> Vec<NewChar> {
        let new: Vec<char> = text.chars().collect();
        let old: Vec<char> = self.chars.iter().map(|c| c.c).collect();
        let prefix = new.iter().zip(&old).take_while(|(a, b)| a == b).count();
        let limit = new.len().min(old.len()) - prefix;
        let suffix = new.iter().rev().zip(old.iter().rev()).take(limit).take_while(|(a, b)| a == b).count();
        let unchanged = self.unchanged();
        let style = unchanged[prefix.max(1) - 1].style.clone();
        let typed = new[prefix..new.len() - suffix].iter().map(|&c| NewChar { c, keep: None, style: style.clone() });
        let end = &unchanged[old.len() - suffix..];
        unchanged[..prefix].iter().cloned().chain(typed).chain(end.iter().cloned()).collect()
    }

    /// Glyph of the page that gives the style at a character; gaps take their left neighbour.
    pub fn glyph_near(&self, index: usize) -> usize {
        let glyph_of = |i: usize| {
            let (line, char) = self.chars.get(i)?.place?;
            let line = &self.lines[line];
            Some(line.glyphs[line.chars[char].glyph?].glyph)
        };
        (0..=index).rev().chain(index + 1..self.chars.len()).find_map(glyph_of).unwrap_or(0)
    }
}

/// A line of the new layout.
#[derive(Clone, Debug, PartialEq)]
pub struct LaidLine {
    /// The characters of the line in the edited text, including a space or line break at its end.
    pub chars: Range<usize>,
    /// Start of the baseline in page space.
    pub origin: Point,
    /// Left edge of every character and the end of the last one, along the baseline from `origin`.
    pub edges: Vec<f32>,
    /// Extent above and below the baseline; `descent` is negative.
    pub ascent: f32,
    pub descent: f32,
}

#[derive(Clone, Debug, Default)]
pub struct BlockChange {
    pub change: TextChange,
    pub lines: Vec<LaidLine>,
    /// Characters that no installed font can show; they were left out.
    pub missing: Vec<char>,
    /// Installed fonts used because the original one lacks a character.
    pub substitutes: Vec<String>,
}

/// Everything about the look of a glyph except its font and the changes the user made.
#[derive(Debug)]
struct Look {
    /// Text space -> page space, without a position.
    matrix: Matrix,
    horizontal_scale: f32,
    render_mode: i32,
    fill: Color,
    stroke: Color,
    /// Font size in text space and in page units.
    text_size: f32,
    page_size: f32,
    /// Horizontal stretching relative to the font size.
    stretch: f32,
    /// Character spacing in page units.
    char_space: f32,
}

/// Something placed on a baseline.
#[derive(Clone)]
struct Cell {
    c: char,
    /// Line and index into its glyphs for a kept glyph.
    kept: Option<(usize, usize)>,
    font: RunFont,
    look: Rc<Look>,
    /// Size compared to the look: 1.0 unless the user has changed it.
    ratio: f32,
    code: u32,
    code_len: u8,
    /// Width for font size 1.
    unit_width: f32,
    x: f32,
    width: f32,
    /// Distance above the baseline.
    dy: f32,
    /// Looks exactly as before and can stay where it is if it does not move.
    unchanged: bool,
}

/// A character on an endless line.
#[derive(Clone, Copy, Debug)]
struct Place {
    x0: f32,
    x1: f32,
    /// First cell that belongs to this character or a later one.
    cell: usize,
}

/// A composed line: position of its baseline in block coordinates, everything else relative to that.
struct Composed {
    chars: Range<usize>,
    u: f32,
    v: f32,
    cells: Vec<Cell>,
    edges: Vec<f32>,
    /// An old line that is taken over as it is, possibly at another height.
    original: Option<usize>,
}

struct Layouter<'a> {
    doc: &'a Document,
    page: &'a PageModel,
    block: &'a TextBlock,
    chars: &'a [NewChar],
    frame: Frame,
    whole: bool,
    /// The user has changed the shape of the block, so every line has to be set anew.
    reshaped: bool,
    fonts: &'a mut FontBook,
    looks: HashMap<LookKey, Rc<Look>>,
    /// Width of a space in the existing text as a fraction of the font size, without stretching for straight
    /// edges, and how much of it may be taken away to fit another word in.
    space: Option<f32>,
    squeeze: f32,
    /// Usual gap between letters in the existing text.
    tracking: Option<f32>,
    missing: Vec<char>,
    substitutes: Vec<String>,
}

/// Show operation to imitate or, without one, the font size; and the new colour.
type LookKey = (Option<usize>, u32, Option<[u8; 3]>);

/// Lays out the characters of an edited block and finds out what has to change on the page.
pub fn layout(
    doc: &Document,
    page: &PageModel,
    block: &TextBlock,
    chars: &[NewChar],
    frame: &Frame,
    fonts: &mut FontBook,
) -> Result<BlockChange> {
    lay_out(doc, page, block, chars, frame, fonts, false)
}

/// The same, but everything is removed and drawn anew, also what could stay as it is.
pub fn layout_whole(
    doc: &Document,
    page: &PageModel,
    block: &TextBlock,
    chars: &[NewChar],
    frame: &Frame,
    fonts: &mut FontBook,
) -> Result<BlockChange> {
    lay_out(doc, page, block, chars, frame, fonts, true)
}

fn lay_out(
    doc: &Document,
    page: &PageModel,
    block: &TextBlock,
    chars: &[NewChar],
    frame: &Frame,
    fonts: &mut FontBook,
    whole: bool,
) -> Result<BlockChange> {
    let space = usual_space(block);
    let mut layouter = Layouter {
        doc,
        page,
        block,
        chars,
        frame: *frame,
        whole,
        reshaped: Frame { offset: Point::new(0.0, 0.0), ..*frame } != block.frame(),
        fonts,
        looks: HashMap::new(),
        space: space.map(|w| w / block.size),
        squeeze: space.map_or(0.0, |w| squeeze(block, w)),
        tracking: letter_gap(block),
        missing: Vec::new(),
        substitutes: Vec::new(),
    };
    let lines = layouter.lines();
    Ok(layouter.build(&lines))
}

/// Widths of the spaces between the words of a line.
fn gaps(line: &Line) -> Vec<f32> {
    let words = line.chars.windows(3).filter(|w| w[1].c == ' ' && w[0].c != ' ' && w[2].c != ' ');
    words.map(|w| w[2].x0 - w[0].x1).filter(|w| *w > 0.0).collect()
}

/// Usual width of a space. Straight edges are made by stretching the spaces of all lines but the last.
fn usual_space(block: &TextBlock) -> Option<f32> {
    let median = |mut widths: Vec<f32>| {
        widths.sort_by(f32::total_cmp);
        widths.get(widths.len() / 2).copied()
    };
    let all: Vec<f32> = block.lines.iter().flat_map(gaps).collect();
    if block.align != Align::Justify {
        return median(all);
    }
    median(gaps(block.lines.last()?)).or(all.into_iter().min_by(f32::total_cmp))
}

/// Largest part of a space that was given up in the existing lines: some programs squeeze words together.
fn squeeze(block: &TextBlock, space: f32) -> f32 {
    if block.align != Align::Justify {
        return 0.0;
    }
    let set = &block.lines[..block.lines.len() - 1];
    let part = |line: &Line| {
        let gaps = gaps(line);
        1.0 - gaps.iter().sum::<f32>() / (gaps.len().max(1) as f32 * space)
    };
    set.iter().filter(|l| !gaps(l).is_empty()).map(part).fold(0.0, f32::max).min(0.4)
}

/// Usual distance between neighbouring letters, if there are enough of them.
fn letter_gap(block: &TextBlock) -> Option<f32> {
    let inner = block.lines.iter().flat_map(|line| line.chars.windows(2));
    let mut gaps: Vec<f32> =
        inner.filter(|w| w.iter().all(|c| c.c.is_alphanumeric())).map(|w| w[1].x0 - w[0].x1).collect();
    gaps.sort_by(f32::total_cmp);
    let middle = *gaps.get(gaps.len() / 2)?;
    (gaps.len() >= 4).then_some(if middle.abs() < 0.01 * block.size { 0.0 } else { middle })
}

/// Spaces at which a line can end.
fn breaks(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{202f}' | '\u{2007}')
}

impl Layouter<'_> {
    /// The character was there before and looks the same.
    fn is_same(&self, i: usize) -> bool {
        let new = &self.chars[i];
        let style = &new.style;
        new.keep.is_some_and(|k| self.block.chars[k].c == new.c)
            && style.face.is_none()
            && style.size.is_none()
            && style.color.is_none()
    }

    fn is_soft(&self, i: usize) -> bool {
        self.chars[i].keep.is_some_and(|k| self.block.chars[k].soft)
    }

    // ---- lines ----

    /// Breaks the text into lines, keeping old ones wherever possible.
    fn lines(&mut self) -> Vec<Composed> {
        let (count, old) = (self.chars.len(), self.block);
        let mut lines: Vec<Composed> = Vec::new();
        let mut start = 0;
        if !self.reshaped {
            for number in 0..self.untouched_lines() {
                let end = old.starts.get(number + 1).copied().unwrap_or(count);
                lines.push(self.original_line(number, start..end, lines.len()));
                start = end;
            }
        }
        let (places, cells) = self.shape(start);
        let shaped = Shaped { first: start, places, cells };
        while start < count {
            if let Some(line) = self.old_line_at(start) {
                // From here on everything is as before.
                for l in line..old.lines.len() {
                    let end = old.starts.get(l + 1).map_or(count, |&s| start + s - old.starts[l]);
                    lines.push(self.original_line(l, start..end, lines.len()));
                    start = end;
                }
                break;
            }
            let end = self.line_end(start, lines.len(), &shaped);
            lines.push(self.compose(start..end, lines.len(), &shaped));
            start = end;
        }
        // The caret needs a line after a line break at the end, and in an empty text.
        if self.chars.last().is_none_or(|c| c.c == '\n') {
            lines.push(self.compose(count..count, lines.len(), &shaped));
        }
        lines
    }

    /// Number of lines at the beginning that the change cannot affect.
    fn untouched_lines(&self) -> usize {
        let old = self.block;
        let same = (0..self.chars.len()).take_while(|&i| self.chars[i].keep == Some(i) && self.is_same(i)).count();
        if same == self.chars.len() && same == old.chars.len() {
            return old.lines.len();
        }
        let line = old.starts.iter().rposition(|&s| s <= same).unwrap_or(0);
        // A shorter first word may fit into the line above.
        let in_first_word = old.starts.get(line).is_some_and(|&s| old.chars[s..same].iter().all(|c| !breaks(c.c)));
        if in_first_word { line.saturating_sub(1) } else { line }
    }

    /// The old line that starts here, if all the rest of the text is unchanged.
    fn old_line_at(&self, start: usize) -> Option<usize> {
        let (count, old) = (self.chars.len(), self.block);
        let k = self.chars[start].keep.filter(|_| !self.reshaped)?;
        let line = old.starts.binary_search(&k).ok()?;
        let same = count - start == old.chars.len() - k
            && (start..count).all(|i| self.chars[i].keep == Some(k + i - start) && self.is_same(i));
        same.then_some(line)
    }

    /// Height of a baseline: where lines exist, new ones use their place.
    fn baseline(&self, number: usize) -> f32 {
        let (old, pitch) = (self.block, self.frame.pitch);
        match old.lines.len() {
            n if pitch != old.pitch || n == 0 => -pitch * number as f32,
            n if number < n => old.line_start(number).y,
            n => old.line_start(n - 1).y - pitch * (number + 1 - n) as f32,
        }
    }

    /// Left and right edge available to a line.
    fn column(&self, number: usize) -> (f32, f32) {
        let frame = &self.frame;
        let keeps_edge = !self.reshaped && matches!(frame.align, Align::Left | Align::Justify);
        if keeps_edge && number < self.block.lines.len() {
            return (self.block.line_start(number).x, frame.right);
        }
        (frame.left + if number == 0 { frame.indent } else { 0.0 }, frame.right)
    }

    /// First character that no longer fits into the line that begins with `start`.
    fn line_end(&self, start: usize, number: usize, shaped: &Shaped) -> usize {
        let (left, right) = self.column(number);
        let width = if self.frame.wraps { right - left } else { f32::INFINITY };
        let mut origin = shaped.at(start).x0;
        let mut spaces = 0.0;
        // Where the line can end: after a space or a hyphen.
        let mut last_break = None;
        for i in start..self.chars.len() {
            let c = self.chars[i].c;
            if c == '\n' {
                return i + 1;
            }
            let p = shaped.at(i);
            if breaks(c) {
                // Spaces at the end of a line hang over the edge.
                spaces += p.x1 - p.x0;
                last_break = Some(i + 1);
                continue;
            }
            if p.x1 - origin > width + self.squeeze * spaces + 0.02 * self.block.size && i > start {
                // A word longer than the column is cut anywhere.
                return last_break.unwrap_or(i);
            }
            let between_letters = i > start
                && self.chars[i - 1].c.is_alphanumeric()
                && self.chars.get(i + 1).is_some_and(|n| n.c.is_alphanumeric());
            if matches!(c, '-' | '\u{2010}' | '\u{ad}') && between_letters {
                last_break = Some(i + 1);
                if self.is_soft(i) {
                    // Not visible if the line goes on.
                    origin += p.x1 - p.x0;
                }
            }
        }
        self.chars.len()
    }

    /// Places the characters of a line in the column.
    fn compose(&self, chars: Range<usize>, number: usize, shaped: &Shaped) -> Composed {
        let mut line = Composed {
            chars: chars.clone(),
            u: 0.0,
            v: self.baseline(number),
            cells: Vec::new(),
            edges: Vec::with_capacity(chars.len() + 1),
            original: None,
        };
        let mut origin = if chars.is_empty() { 0.0 } else { shaped.at(chars.start).x0 };
        let mut end = 0.0;
        for i in chars.clone() {
            let p = shaped.at(i);
            line.edges.push(p.x0 - origin);
            if self.is_soft(i) && i + 1 < chars.end {
                origin += p.x1 - p.x0;
            } else {
                let cells = shaped.cells_of(i).iter();
                line.cells.extend(cells.map(|c| Cell { x: c.x - origin, ..c.clone() }));
            }
            end = p.x1 - origin;
        }
        line.edges.push(end);

        let is_space = |n: usize| self.chars[chars.start + n].c.is_whitespace();
        let visible = (0..chars.len()).rposition(|n| !is_space(n)).map_or(0, |n| n + 1);
        let width = line.edges[visible];
        let (left, right) = self.column(number);
        line.u = match self.frame.align {
            Align::Left | Align::Justify => left,
            Align::Right => right - width,
            Align::Center => (left + right - width) / 2.0,
        };
        let goes_on = chars.end < self.chars.len() && self.chars[chars.end - 1].c != '\n';
        if self.frame.align == Align::Justify && goes_on && self.frame.wraps {
            // Spaces inside the line share what is left of the width.
            let inner: Vec<f32> = (0..visible).filter(|&n| is_space(n)).map(|n| line.edges[n]).collect();
            let extra = (right - left - width) / inner.len().max(1) as f32;
            let shift = |x: f32| extra * inner.iter().filter(|&&space| space < x - 1e-3).count() as f32;
            line.cells.iter_mut().for_each(|c| c.x += shift(c.x));
            line.edges.iter_mut().for_each(|e| *e += shift(*e));
        }
        line
    }

    /// Takes over an old line as it is.
    fn original_line(&mut self, line: usize, chars: Range<usize>, number: usize) -> Composed {
        let old = &self.block.lines[line];
        let mut edges: Vec<f32> = old.chars.iter().map(|c| c.x0).collect();
        edges.resize(chars.len() + 1, old.chars.last().map_or(0.0, |c| c.x1));
        let cells = (0..old.glyphs.len()).map(|g| self.kept_cell((line, g), old.glyphs[g].x, 1.0, None)).collect();
        let v = self.baseline(number);
        Composed { chars, u: self.block.line_start(line).x, v, cells, edges, original: Some(line) }
    }

    // ---- characters ----

    fn kept_cell(&mut self, (line, g): (usize, usize), x: f32, ratio: f32, color: Option<[u8; 3]>) -> Cell {
        let glyph = &self.block.lines[line].glyphs[g];
        let placed = &self.page.glyphs[glyph.glyph];
        let state = &self.page.show_of(glyph.glyph).state;
        Cell {
            c: placed.glyph.text().next().unwrap_or(' '),
            kept: Some((line, g)),
            font: RunFont::Page(state.font.unwrap_or(0), state.font_name.clone()),
            look: self.look(&CharStyle { color, ..CharStyle::like(glyph.glyph) }),
            ratio,
            code: placed.glyph.code,
            code_len: placed.glyph.code_len,
            unit_width: placed.glyph.width,
            x,
            width: glyph.width * ratio,
            dy: glyph.dy * ratio,
            unchanged: ratio == 1.0 && color.is_none(),
        }
    }

    fn look(&mut self, style: &CharStyle) -> Rc<Look> {
        let show = style.like.map(|g| self.page.glyphs[g].show);
        let size = style.size.unwrap_or(self.block.size);
        let key = (show, if show.is_none() { size.to_bits() } else { 0 }, style.color);
        if let Some(look) = self.looks.get(&key) {
            return look.clone();
        }
        let color = style.color.map(|rgb| (rgb_color(rgb, false), rgb_color(rgb, true)));
        let look = match show.map(|s| &self.page.shows[s]) {
            Some(show) => {
                let state = &show.state;
                let m = show.glyph_matrix(0.0);
                let along = m.apply_vector(Point::new(1.0, 0.0));
                let along = along.x.hypot(along.y);
                let page_size = m.det().abs() / along;
                let (fill, stroke) = color.unwrap_or_else(|| (state.fill.clone(), state.stroke.clone()));
                Look {
                    matrix: placed_like(show, Point::new(0.0, 0.0)),
                    horizontal_scale: state.horizontal_scale,
                    render_mode: state.render_mode,
                    fill,
                    stroke,
                    text_size: state.size,
                    page_size,
                    stretch: along / page_size,
                    char_space: state.char_space * along / state.size,
                }
            }
            None => {
                let d = self.block.dir;
                let (fill, stroke) = color.unwrap_or_else(|| (rgb_color([0; 3], false), rgb_color([0; 3], true)));
                Look {
                    matrix: Matrix::new(d.x, d.y, -d.y, d.x, 0.0, 0.0),
                    horizontal_scale: 1.0,
                    render_mode: 0,
                    fill,
                    stroke,
                    text_size: size,
                    page_size: size,
                    stretch: 1.0,
                    char_space: 0.0,
                }
            }
        };
        let look = Rc::new(look);
        self.looks.insert(key, look.clone());
        look
    }

    /// Distance of a glyph from its baseline: new characters next to a superscript join it.
    fn rise_of(&self, glyph: usize) -> f32 {
        let found = self.block.lines.iter().flat_map(|l| &l.glyphs).find(|g| g.glyph == glyph);
        found.map_or(0.0, |g| g.dy)
    }

    /// Places all characters from `start` on one endless line.
    fn shape(&mut self, start: usize) -> (Vec<Place>, Vec<Cell>) {
        let (block, chars) = (self.block, self.chars);
        let justified = self.frame.align == Align::Justify;
        let mut places: Vec<Place> = Vec::with_capacity(chars.len() - start);
        let mut cells: Vec<Cell> = Vec::new();
        let mut pen = 0.0f32;
        // Line, index and right edge of the previous character, if it was kept.
        let mut previous: Option<(usize, usize, f32)> = None;

        let mut i = start;
        while i < chars.len() {
            let new = &chars[i];
            let look = self.look(&new.style);
            let ratio = new.style.size.map_or(1.0, |s| s / look.page_size);
            let mut place = Place { x0: pen, x1: pen, cell: cells.len() };
            let old = new.keep.and_then(|k| block.chars[k].place).map(|(l, k)| (l, k, &block.lines[l].chars[k]));
            match old {
                // A space that exists only as a gap between words.
                Some((l, k, old)) if old.glyph.is_none() => {
                    let width = if justified { self.natural_space(&look) } else { old.x1 - old.x0 };
                    pen += width * ratio;
                    previous = Some((l, k, old.x1));
                }
                // A ligature survives only as a whole.
                Some((l, k, old)) if new.style.face.is_none() && self.whole_ligature(i) => {
                    let g = old.glyph.expect("checked above");
                    let glyph = &block.lines[l].glyphs[g];
                    let is_space = old.c.is_whitespace();
                    // The distance to the previous character stays the same.
                    let x = match previous {
                        Some((line, p, end)) if line == l && p + 1 == k => pen + (old.x0 - end) * ratio,
                        _ => pen,
                    };
                    let width = glyph.width * ratio;
                    let parts = usize::from(old.part.1).max(1);
                    cells.push(self.kept_cell((l, g), x, ratio, new.style.color));
                    for part in 0..parts {
                        let edge = |n: usize| x + width * n as f32 / parts as f32;
                        let cell = if part == 0 { cells.len() - 1 } else { cells.len() };
                        places.push(Place { x0: edge(part), x1: edge(part + 1), cell });
                    }
                    // Spaces can be wider than their glyph, to fill the line.
                    let next = block.lines[l].chars.get(k + parts).filter(|_| is_space);
                    let end = next.map_or(glyph.x + glyph.width, |n| n.x0);
                    pen = if justified && is_space {
                        x + self.natural_space(&look) * ratio
                    } else {
                        x + (end - glyph.x) * ratio
                    };
                    places.last_mut().expect("just added").x1 = if is_space { pen } else { x + width };
                    previous = Some((l, k + parts - 1, end));
                    i += parts;
                    continue;
                }
                _ if new.c == '\n' => previous = None,
                _ => {
                    previous = None;
                    let found = self.find_glyph(new);
                    if new.c.is_whitespace() && (found.is_none() || self.space.is_some()) {
                        // Spaces follow the rhythm of the text.
                        let width = self.natural_space(&look) * ratio;
                        if let Some(glyph) = found {
                            cells.push(self.new_cell(new, &look, ratio, glyph, pen, width));
                        }
                        pen += width;
                    } else if let Some(glyph) = found.or_else(|| self.substitute(new)) {
                        let width = glyph.3 * look.page_size * look.stretch * ratio;
                        cells.push(self.new_cell(new, &look, ratio, glyph, pen, width));
                        pen += width;
                        place.x1 = pen;
                        places.push(place);
                        pen += self.tracking.unwrap_or(look.char_space) * ratio;
                        i += 1;
                        continue;
                    } else {
                        self.missing.push(new.c);
                    }
                }
            }
            place.x1 = pen;
            places.push(place);
            i += 1;
        }
        (places, cells)
    }

    /// Font, code, code length and width of a character in the font it is supposed to have.
    fn find_glyph(&mut self, new: &NewChar) -> Option<(RunFont, u32, u8, f32)> {
        if let Some(face) = new.style.face {
            let (gid, width) = self.fonts.face_glyph(face, new.c)?;
            return Some((RunFont::System(face), gid, 2, width));
        }
        let state = &self.page.show_of(new.style.like?).state;
        let font = state.font.filter(|&f| !self.page.fonts[f].info.type3 && !state.font_name.is_empty())?;
        let glyph = self.fonts.page_glyph(self.doc, self.page, font, new.c)?;
        Some((RunFont::Page(font, state.font_name.clone()), glyph.code, glyph.code_len, glyph.width))
    }

    /// An installed font for a character that the wanted one does not have.
    fn substitute(&mut self, new: &NewChar) -> Option<(RunFont, u32, u8, f32)> {
        let faces = system_fonts().faces();
        let face = match (new.style.face, new.style.like) {
            (Some(face), _) => self.fonts.fallback_face(faces[face].bold, faces[face].italic, new.c)?,
            (None, Some(glyph)) => {
                let font = &self.page.fonts[self.page.show_of(glyph).state.font?];
                self.fonts.similar_face(font, new.c)?
            }
            (None, None) => self.fonts.fallback_face(false, false, new.c)?,
        };
        let (gid, width) = self.fonts.face_glyph(face, new.c)?;
        let name = &faces[face].full_name;
        if !self.substitutes.contains(name) {
            self.substitutes.push(name.clone());
        }
        Some((RunFont::System(face), gid, 2, width))
    }

    fn new_cell(
        &self,
        new: &NewChar,
        look: &Rc<Look>,
        ratio: f32,
        (font, code, code_len, unit_width): (RunFont, u32, u8, f32),
        x: f32,
        width: f32,
    ) -> Cell {
        let dy = new.style.like.map_or(0.0, |g| self.rise_of(g)) * ratio;
        let look = look.clone();
        Cell { c: new.c, kept: None, font, look, ratio, code, code_len, unit_width, x, width, dy, unchanged: false }
    }

    /// Every part of the ligature at `chars[i]` is still there, in order and with one style.
    fn whole_ligature(&self, i: usize) -> bool {
        let first = &self.chars[i];
        let Some(k) = first.keep else { return false };
        let Some((line, char)) = self.block.chars[k].place else { return false };
        let (part, count) = self.block.lines[line].chars[char].part;
        part == 0
            && (1..usize::from(count)).all(|n| {
                self.chars.get(i + n).is_some_and(|c| {
                    c.keep == Some(k + n) && c.style == CharStyle { like: c.style.like, ..first.style.clone() }
                })
            })
    }

    /// Width of a space that is not stretched.
    fn natural_space(&self, look: &Look) -> f32 {
        match self.space {
            Some(width) => width * look.page_size,
            None => 0.25 * look.page_size * look.stretch + look.char_space,
        }
    }

    // ---- the change on the page ----

    /// Compares the new lines with the page: what did not move stays, the rest is drawn anew.
    fn build(mut self, lines: &[Composed]) -> BlockChange {
        let block = self.block;
        let moved = self.whole || self.frame.offset != Point::new(0.0, 0.0);
        let mut stays: Vec<Vec<bool>> = block.lines.iter().map(|l| vec![false; l.glyphs.len()]).collect();
        let mut result = BlockChange::default();
        let mut bounds = Rect::EMPTY;
        for line in lines {
            let origin = block.at(line.u, line.v);
            let origin = Point::new(origin.x + self.frame.offset.x, origin.y + self.frame.offset.y);
            let (ascent, descent) = self.extent(line);
            let mut cells: Vec<&Cell> = Vec::new();
            for cell in &line.cells {
                if let Some((l, g)) = cell.kept.filter(|_| cell.unchanged && !moved) {
                    let start = block.line_start(l);
                    let tolerance = 0.002 * block.size;
                    let du = start.x + block.lines[l].glyphs[g].x - line.u - cell.x;
                    if du.abs() < tolerance && (start.y - line.v).abs() < tolerance {
                        stays[l][g] = true;
                        continue;
                    }
                }
                cells.push(cell);
                for (x, y) in
                    [(cell.x, descent), (cell.x + cell.width, ascent), (cell.x, ascent), (cell.x + cell.width, descent)]
                {
                    let d = block.dir;
                    bounds.include(Point::new(origin.x + d.x * x - d.y * y, origin.y + d.y * x + d.x * y));
                }
            }
            result.change.runs.extend(self.runs(origin, &cells));
            let (chars, edges) = (line.chars.clone(), line.edges.clone());
            result.lines.push(LaidLine { chars, origin, edges, ascent, descent });
        }

        let page = self.page;
        let change = &mut result.change;
        change.scope = block.scope;
        change.bounds = bounds;
        for (line, stays) in block.lines.iter().zip(&stays) {
            for (glyph, _) in line.glyphs.iter().zip(stays).filter(|(_, stays)| !**stays) {
                change.remove.push(glyph.glyph);
                change.remove.extend(&glyph.shadows);
            }
        }
        // Invisible spaces to the right would end up between the letters of a longer line.
        let own: HashSet<usize> = block.lines.iter().flat_map(|l| &l.glyphs).map(|g| g.glyph).collect();
        for (number, line) in block.lines.iter().enumerate().filter(|_| !moved) {
            let start = block.line_start(number).x;
            let new_end = lines.get(number).map_or(0.0, |l| l.u + l.edges.last().unwrap_or(&0.0)) - start;
            let old_end = line.width();
            if new_end <= old_end {
                continue;
            }
            for (index, glyph) in page.glyphs.iter().enumerate() {
                let at = line.to_local(glyph.origin);
                if at.y.abs() < 0.2 * line.size
                    && at.x > old_end - 0.1 * line.size
                    && at.x < new_end
                    && page.shows[glyph.show].scope == line.scope
                    && !own.contains(&index)
                    && is_blank(page, index)
                {
                    change.remove.push(index);
                }
            }
        }
        // The new text takes the place of the first removed glyph in the drawing order.
        let first_removed = change.remove.iter().map(|&g| page.glyphs[g].show).min();
        let last_glyph = block.lines.last().and_then(|l| l.glyphs.last());
        change.at = first_removed.or(last_glyph.map(|g| page.glyphs[g.glyph].show));
        (result.missing, result.substitutes) = (self.missing, self.substitutes);
        result
    }

    /// Height of a line above and below its baseline.
    fn extent(&mut self, line: &Composed) -> (f32, f32) {
        if let Some(number) = line.original {
            return (self.block.lines[number].ascent, self.block.lines[number].descent);
        }
        let mut extent = (0.0f32, 0.0f32);
        for cell in &line.cells {
            let (ascent, descent) = match cell.font {
                RunFont::Page(font, _) => line_metrics(&self.page.fonts[font].info),
                RunFont::System(face) => self.fonts.face_metrics(face),
            };
            let size = cell.look.page_size * cell.ratio;
            extent = (extent.0.max(ascent * size + cell.dy), extent.1.min(descent * size + cell.dy));
        }
        if line.cells.is_empty() {
            let style = self.chars.get(line.chars.start).or(self.chars.last()).map(|c| c.style.clone());
            let size = style.and_then(|s| s.size).unwrap_or(self.block.size);
            extent = (0.9 * size, -0.22 * size);
        }
        extent
    }

    fn runs(&self, origin: Point, cells: &[&Cell]) -> Vec<Run> {
        let (page, block) = (self.page, self.block);
        let shadows_of = |c: &Cell| c.kept.map_or(&[][..], |(l, g)| &block.lines[l].glyphs[g].shadows);
        let mut runs: Vec<Run> = Vec::new();
        // Copies that make text look bold move together with their glyph: they form extra layers.
        let layers = cells.iter().map(|c| shadows_of(c).len()).max().unwrap_or(0);
        for layer in 0..=layers {
            let mut open = false;
            for cell in cells {
                let (mut x, mut dy, mut matrix) = (cell.x, cell.dy, cell.look.matrix);
                if layer > 0 {
                    let Some(&shadow) = shadows_of(cell).get(layer - 1) else {
                        open = false;
                        continue;
                    };
                    let (l, g) = cell.kept.expect("only kept glyphs have copies");
                    let (line, glyph) = (&block.lines[l], &block.lines[l].glyphs[g]);
                    let offset = line.to_local(page.glyphs[shadow].origin);
                    (x, dy) = (x + offset.x - glyph.x, dy + offset.y - glyph.dy);
                    matrix = placed_like(page.show_of(shadow), Point::new(0.0, 0.0));
                }
                let d = block.dir;
                (matrix.e, matrix.f) = (origin.x - d.y * dy, origin.y + d.x * dy);
                let scale = matrix.a.hypot(matrix.b);
                let glyph = RunGlyph {
                    c: cell.c,
                    code: cell.code,
                    code_len: cell.code_len,
                    x: x / scale,
                    width: cell.unit_width,
                };
                let look = &cell.look;
                let run = Run {
                    font: cell.font.clone(),
                    size: look.text_size * cell.ratio,
                    horizontal_scale: look.horizontal_scale,
                    render_mode: look.render_mode,
                    fill: look.fill.clone(),
                    stroke: look.stroke.clone(),
                    matrix,
                    glyphs: vec![glyph],
                };
                match runs.last_mut() {
                    Some(last) if open && same_look(last, &run) => last.glyphs.push(glyph),
                    _ => runs.push(run),
                }
                open = true;
            }
        }
        runs
    }
}

/// Characters from number `first` on, placed on one endless line.
struct Shaped {
    first: usize,
    places: Vec<Place>,
    cells: Vec<Cell>,
}

impl Shaped {
    fn at(&self, i: usize) -> Place {
        self.places[i - self.first]
    }

    fn cells_of(&self, i: usize) -> &[Cell] {
        let end = self.places.get(i + 1 - self.first).map_or(self.cells.len(), |p| p.cell);
        &self.cells[self.at(i).cell.min(end)..end]
    }
}

fn same_look(a: &Run, b: &Run) -> bool {
    let close = |x: &Matrix, y: &Matrix| {
        [(x.a, y.a), (x.b, y.b), (x.c, y.c), (x.d, y.d), (x.e, y.e), (x.f, y.f)]
            .iter()
            .all(|(x, y)| (x - y).abs() < 1e-3)
    };
    a.font == b.font
        && a.size == b.size
        && a.horizontal_scale == b.horizontal_scale
        && a.render_mode == b.render_mode
        && a.fill == b.fill
        && a.stroke == b.stroke
        && a.glyphs[0].code_len == b.glyphs[0].code_len
        && close(&a.matrix, &b.matrix)
}

pub fn rgb_color(rgb: [u8; 3], stroke: bool) -> Color {
    let v = |i: usize| f32::from(rgb[i]) / 255.0;
    let code = format!("{:.3} {:.3} {:.3} {}", v(0), v(1), v(2), if stroke { "RG" } else { "rg" });
    Color { code: Arc::from(code.into_bytes()), rgb }
}
