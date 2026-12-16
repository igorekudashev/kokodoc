//! Groups lines into blocks that are edited as a whole: paragraphs, or single lines.
//!
//! A PDF knows nothing about paragraphs. Lines belong together when they follow each other at an even
//! distance, share their edges or their middle, and look alike. A line that had room for the first word of
//! the next one ends its paragraph. When in doubt lines stay separate: editing a line that is part of
//! something larger is harmless, while flowing unrelated lines together is not.

use kokodoc_mupdf::{Point, Quad, Rect};

use super::lines::Line;
use super::model::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    /// Both edges are straight.
    Justify,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockChar {
    pub c: char,
    /// Line and index into [`Line::chars`]; `None` for the space between two lines.
    pub place: Option<(usize, usize)>,
    /// A hyphen that only splits a word at the end of a line.
    pub soft: bool,
}

/// Text that is edited as a whole. Positions are measured along the baseline (u) and upwards (v) from the
/// start of the first baseline.
#[derive(Clone, Debug)]
pub struct TextBlock {
    pub scope: usize,
    /// Existing lines from top to bottom; none for new text.
    pub lines: Vec<Line>,
    pub chars: Vec<BlockChar>,
    /// Index in `chars` of the first character of every line.
    pub starts: Vec<usize>,
    /// Start of the first baseline in page space, and the writing direction.
    pub origin: Point,
    pub dir: Point,
    /// Font size in page units.
    pub size: f32,
    pub align: Align,
    /// Edges of the column.
    pub left: f32,
    pub right: f32,
    /// Start of the first line relative to `left`.
    pub indent: f32,
    /// Distance between baselines.
    pub pitch: f32,
    /// Words that do not fit move to the next line. Single lines just grow.
    pub wraps: bool,
}

/// Usual distance between baselines as a fraction of the font size.
pub const PITCH: f32 = 1.2;

impl TextBlock {
    /// A place for new text. `dir` is the direction in which the reader sees text run.
    pub fn new(origin: Point, dir: Point, size: f32) -> Self {
        Self {
            scope: 0,
            lines: Vec::new(),
            chars: Vec::new(),
            starts: Vec::new(),
            origin,
            dir,
            size,
            align: Align::Left,
            left: 0.0,
            right: 0.0,
            indent: 0.0,
            pitch: PITCH * size,
            wraps: false,
        }
    }

    pub fn from_line(line: Line) -> Self {
        Self::from_lines(vec![line])
    }

    fn from_lines(lines: Vec<Line>) -> Self {
        Self::collect_lines(lines, false)
    }

    /// The user chose the line breaks. A visible hyphen may belong to a name or an identifier.
    pub(crate) fn manual(lines: Vec<Line>) -> Self {
        Self::collect_lines(lines, true)
    }

    fn collect_lines(lines: Vec<Line>, manual: bool) -> Self {
        let first = &lines[0];
        let mut block = Self { scope: first.scope, ..Self::new(first.origin, first.dir, first.size) };
        for (number, line) in lines.iter().enumerate() {
            let separate = if manual {
                manual_space(block.chars.last().map(|c| c.c), line.chars.first().map(|c| c.c))
            } else {
                number > 0 && !block.chars.last().is_some_and(|c| c.soft || c.c.is_whitespace())
            };
            if separate {
                block.chars.push(BlockChar { c: ' ', place: None, soft: false });
            }
            block.starts.push(block.chars.len());
            let next = lines.get(number + 1);
            let last = line.chars.len().saturating_sub(1);
            block.chars.extend(line.chars.iter().enumerate().map(|(i, c)| BlockChar {
                c: c.c,
                place: Some((number, i)),
                soft: !manual && i == last && next.is_some_and(|next| splits_word(line, next)),
            }));
        }
        block.right = lines.iter().map(|l| first.to_local(l.origin).x + l.visible_width()).fold(0.0, f32::max);
        block.lines = lines;
        block
    }

    /// Start of a line in block coordinates.
    pub fn line_start(&self, line: usize) -> Point {
        self.to_local(self.lines[line].origin)
    }

    /// Point on the page for block coordinates.
    pub fn at(&self, u: f32, v: f32) -> Point {
        let (o, d) = (self.origin, self.dir);
        Point::new(o.x + d.x * u - d.y * v, o.y + d.y * u + d.x * v)
    }

    pub fn to_local(&self, p: Point) -> Point {
        let (dx, dy) = (p.x - self.origin.x, p.y - self.origin.y);
        Point::new(dx * self.dir.x + dy * self.dir.y, dy * self.dir.x - dx * self.dir.y)
    }

    pub fn text(&self) -> String {
        self.chars.iter().map(|c| c.c).collect()
    }

    /// Box around all lines, parallel to the text.
    pub fn quad(&self) -> Quad {
        let mut area = Rect::EMPTY;
        for (i, line) in self.lines.iter().enumerate() {
            let start = self.line_start(i);
            let box_ = Rect::new(start.x, start.y + line.descent, start.x + line.width(), start.y + line.ascent);
            area = area.union(&box_);
        }
        Quad {
            ul: self.at(area.x0, area.y1),
            ur: self.at(area.x1, area.y1),
            ll: self.at(area.x0, area.y0),
            lr: self.at(area.x1, area.y0),
        }
    }
}

/// A virtual space is part of the editable text, but has no corresponding PDF glyph.
pub(crate) fn manual_space(left: Option<char>, right: Option<char>) -> bool {
    left.is_some_and(|c| !c.is_whitespace() && !matches!(c, '-' | '\u{2010}' | '\u{ad}'))
        && right.is_some_and(|c| !c.is_whitespace())
}

/// Whether the hyphen at the end of a line is there only because of the line break.
fn splits_word(line: &Line, next: &Line) -> bool {
    let chars: Vec<char> = line.chars.iter().map(|c| c.c).collect();
    let Some((&('-' | '\u{2010}' | '\u{ad}'), before)) = chars.split_last() else { return false };
    let left: String = before.iter().rev().take_while(|c| c.is_alphabetic()).collect();
    let left: String = left.chars().rev().collect::<String>().to_lowercase();
    let right: String = next.chars.iter().map(|c| c.c).take_while(|c| c.is_alphabetic()).collect();
    // Words that are written with a hyphen anyway.
    const FIRST: &[&str] = &["кое", "кой", "из", "во", "по", "всё", "все", "как", "что", "кто", "где", "self", "non"];
    const SECOND: &[&str] = &["то", "либо", "нибудь", "таки", "ка", "за", "под", "первых", "вторых", "третьих"];
    let starts_small = right.chars().next().is_some_and(char::is_lowercase);
    !left.is_empty()
        && starts_small
        && !FIRST.contains(&left.as_str())
        && !SECOND.contains(&right.to_lowercase().as_str())
}

/// A line in the coordinates of its direction.
struct Row {
    index: usize,
    u0: f32,
    u1: f32,
    v: f32,
    size: f32,
    /// Width of the first word, and of a space.
    word: f32,
    space: f32,
    /// Most of it is bold, and whether only a part of it is.
    bold: bool,
    partly_bold: bool,
    bullet: bool,
    /// Ends with a row of dots and a page number.
    in_contents: bool,
    /// Begins or ends like a sentence.
    capital: bool,
    full_stop: bool,
    /// Other short texts on the same baseline: typical of tables.
    in_table: bool,
    /// There is more text to the right on the same baseline: another column.
    followed: bool,
}

/// Groups the visible lines of a page into blocks, in reading order.
pub fn find_blocks(page: &PageModel, lines: &[Line]) -> Vec<TextBlock> {
    let mut blocks = Vec::new();
    let mut done = vec![false; lines.len()];
    for first in 0..lines.len() {
        if done[first] || lines[first].hidden {
            continue;
        }
        // All lines with the same direction in the same stream.
        let (scope, dir) = (lines[first].scope, lines[first].dir);
        let group: Vec<usize> = (first..lines.len())
            .filter(|&i| !done[i] && !lines[i].hidden && lines[i].scope == scope && lines[i].dir == dir)
            .collect();
        group.iter().for_each(|&i| done[i] = true);
        let rows = rows(page, lines, &group, dir);
        let rules: Vec<Rect> = page.rules.iter().map(|r| turned(r, dir)).collect();
        let column = rows.iter().fold((f32::MAX, f32::MIN), |(a, b), r| (a.min(r.u0), b.max(r.u1)));
        for chain in chains(&rows, &rules) {
            for part in split_chain(&rows, &chain) {
                blocks.push(make_block(lines, &rows, part, column));
            }
        }
    }
    // Reading order for upright text.
    blocks.sort_by(|a, b| b.origin.y.total_cmp(&a.origin.y).then(a.origin.x.total_cmp(&b.origin.x)));
    blocks
}

fn turned(r: &Rect, dir: Point) -> Rect {
    let mut out = Rect::EMPTY;
    for (x, y) in [(r.x0, r.y0), (r.x1, r.y1)] {
        out.include(Point::new(x * dir.x + y * dir.y, y * dir.x - x * dir.y));
    }
    out
}

fn rows(page: &PageModel, lines: &[Line], group: &[usize], dir: Point) -> Vec<Row> {
    let mut rows: Vec<Row> = group
        .iter()
        .map(|&index| {
            let line = &lines[index];
            let o = line.origin;
            let u0 = o.x * dir.x + o.y * dir.y;
            let word_end = line.chars.iter().position(|c| c.c.is_whitespace()).unwrap_or(line.chars.len());
            let word = line.chars[..word_end].last().map_or(0.0, |c| c.x1);
            let spaces: Vec<f32> =
                line.chars.iter().filter(|c| c.c == ' ').map(|c| c.x1 - c.x0).filter(|w| *w > 0.0).collect();
            let bold = |g: &super::lines::LineGlyph| {
                let shadowed = !g.shadows.is_empty();
                shadowed || page.font_of(&page.show_of(g.glyph).state).is_some_and(|f| f.info.bold)
            };
            let bold = line.glyphs.iter().filter(|g| bold(g)).count();
            Row {
                index,
                u0,
                u1: u0 + line.visible_width(),
                v: o.y * dir.x - o.x * dir.y,
                size: line.size,
                word,
                space: spaces.iter().copied().fold(f32::MAX, f32::min).min(0.3 * line.size),
                bold: bold * 2 > line.glyphs.len(),
                partly_bold: (1..line.glyphs.len()).contains(&bold),
                bullet: starts_with_bullet(line),
                in_contents: is_contents_entry(line),
                capital: line.chars.first().is_some_and(|c| !c.c.is_lowercase()),
                full_stop: line
                    .chars
                    .iter()
                    .rev()
                    .find(|c| !c.c.is_whitespace())
                    .is_some_and(|c| ".!?:;)»”\"".contains(c.c)),
                in_table: false,
                followed: false,
            }
        })
        .collect();
    rows.sort_by(|a, b| b.v.total_cmp(&a.v).then(a.u0.total_cmp(&b.u0)));

    // Neighbours on the same baseline.
    let mut start = 0;
    while start < rows.len() {
        let tolerance = 0.15 * rows[start].size;
        let end = start + rows[start..].iter().take_while(|r| rows[start].v - r.v <= tolerance).count();
        for i in start..end {
            let others = rows[start..end].iter().enumerate().filter(|(k, _)| start + k != i);
            let short = others.filter(|(_, r)| r.u1 - r.u0 < MIN_WRAP_WIDTH * r.size).count();
            rows[i].in_table = short > 0;
            rows[i].followed = rows[start..end].iter().any(|r| r.u0 > rows[i].u1);
        }
        start = end;
    }
    rows
}

/// Narrower columns than this (in font sizes) are rather a list or a table than flowing text.
const MIN_WRAP_WIDTH: f32 = 15.0;

fn starts_with_bullet(line: &Line) -> bool {
    let text: Vec<char> = line.chars.iter().take(6).map(|c| c.c).collect();
    let Some(&first) = text.first() else { return false };
    if "•·▪▫◦‣●○■□◆◇♦❖►▶➢➤→✓✔✗☐☑★❑❒\u{f0b7}\u{f0a7}\u{f0d8}\u{f076}\u{f0fc}".contains(first)
    {
        return true;
    }
    if matches!(first, '-' | '–' | '—' | '−' | '*') {
        return text.get(1).is_some_and(|c| c.is_whitespace());
    }
    // "1.", "12)", "1.2.", "a)"
    let label = text.iter().take_while(|c| c.is_ascii_digit() || **c == '.').count();
    if label > 0 {
        let end = text.get(label).copied().unwrap_or(' ');
        return (text[label - 1] == '.' && end.is_whitespace()) || end == ')';
    }
    first.is_alphabetic() && text.get(1) == Some(&')')
}

/// "Introduction . . . . . 12": a line of a table of contents.
fn is_contents_entry(line: &Line) -> bool {
    let text = line.text();
    let number = text.trim_end().trim_end_matches(char::is_alphanumeric);
    let dots = number.chars().rev().take_while(|c| matches!(c, '.' | '…' | '·' | '_' | ' '));
    number.len() < text.trim_end().len() && dots.filter(|c| *c != ' ').count() > 3
}

/// Lines that follow each other at an even distance, below each other and in the same size.
fn chains(rows: &[Row], rules: &[Rect]) -> Vec<Vec<usize>> {
    let mut chains: Vec<(Vec<usize>, Option<f32>)> = Vec::new();
    // Chains that can still grow; rows come from top to bottom.
    let mut open: Vec<usize> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        open.retain(|&c| {
            let last = &rows[*chains[c].0.last().unwrap()];
            last.v - row.v < 2.2 * last.size.max(row.size)
        });
        let fits = |&c: &usize| {
            let (members, pitch): &(Vec<usize>, Option<f32>) = &chains[c];
            let last = &rows[*members.last().unwrap()];
            let size = last.size.max(row.size);
            let distance = last.v - row.v;
            let even = match pitch {
                Some(p) => (distance - p).abs() < 0.1 * size + 0.3,
                None => (0.85 * size..1.9 * size).contains(&distance),
            };
            let overlap = last.u1.min(row.u1) - last.u0.max(row.u0);
            even && overlap > 0.0
                && (last.size / row.size - 1.0).abs() < 0.12
                && (last.u0 - row.u0).abs() < 60.0 * size
                && !(last.in_table && row.in_table)
                && !separated(last, row, rules)
        };
        // The nearest chain above.
        let best = open.iter().copied().filter(fits).min_by(|&a, &b| {
            let v = |c: usize| rows[*chains[c].0.last().unwrap()].v;
            v(a).total_cmp(&v(b))
        });
        match best {
            Some(c) => {
                let last = &rows[*chains[c].0.last().unwrap()];
                let distance = last.v - row.v;
                chains[c].1.get_or_insert(distance);
                chains[c].0.push(i);
            }
            None => {
                open.push(chains.len());
                chains.push((vec![i], None));
            }
        }
    }
    chains.into_iter().map(|(members, _)| members).collect()
}

/// A ruled line runs between two rows. Underlines are closer to their text and do not count.
fn separated(above: &Row, below: &Row, rules: &[Rect]) -> bool {
    let (top, bottom) = (above.v - 0.28 * above.size, below.v + 0.8 * below.size);
    let (left, right) = (above.u0.max(below.u0), above.u1.min(below.u1));
    rules.iter().any(|r| r.y0 < top && r.y1 > bottom && r.x0 < right && r.x1 > left)
}

/// Cuts a chain where one paragraph ends and the next one begins.
fn split_chain(rows: &[Row], chain: &[usize]) -> Vec<Vec<usize>> {
    let (right, is_certain) = column_edge(rows, chain);
    let left = chain.iter().map(|&i| rows[i].u0).fold(f32::MAX, f32::min);
    let is_doubtful = !is_certain && right - left < 2.0 * MIN_WRAP_WIDTH * rows[chain[0]].size;
    let mut parts: Vec<Vec<usize>> = Vec::new();
    for &next in chain {
        let (last, this) = (parts.last().map(|p| &rows[p[p.len() - 1]]), &rows[next]);
        // Two or three short lines say little about the width of the column: sentences are rather paragraphs.
        let new_sentence = is_doubtful && this.capital && last.is_some_and(|l| l.full_stop);
        match parts.last_mut() {
            Some(part) if !new_sentence && continues(rows, part, this, right) => part.push(next),
            _ => parts.push(vec![next]),
        }
    }
    parts
}

/// Right edge of the column that a chain of lines is set in, and whether the lines leave no doubt about it.
fn column_edge(rows: &[Row], chain: &[usize]) -> (f32, bool) {
    let own = chain.iter().map(|&i| rows[i].u1).fold(f32::MIN, f32::max);
    let size = rows[chain[0]].size;
    let straight = chain.iter().filter(|&&i| own - rows[i].u1 < 0.12 * size).count();
    let long = chain.iter().filter(|&&i| own - rows[i].u1 < 0.2 * (own - rows[i].u0)).count();
    let is_certain = straight > 2 || (long > 2 && 2 * long > chain.len());
    if straight > 2 || chain.len() > 4 || chain.iter().any(|&i| rows[i].followed) {
        return (own, is_certain);
    }
    // Two or three short lines say little: text with the same left edge shows how far lines can reach.
    let left = chain.iter().map(|&i| rows[i].u0).fold(f32::MAX, f32::min);
    let similar = rows.iter().filter(|r| (r.u0 - left).abs() < 3.0 * size && !r.followed);
    (similar.map(|r| r.u1).fold(own, f32::max), is_certain)
}

/// Whether a line belongs to the paragraph above it. `right`: right edge of the column.
fn continues(rows: &[Row], part: &[usize], this: &Row, right: f32) -> bool {
    let (first, last) = (&rows[part[0]], &rows[*part.last().unwrap()]);
    let size = this.size;
    let near = |a: f32, b: f32| (a - b).abs() < 0.3 * size;
    let middle = |r: &Row| (r.u0 + r.u1) / 2.0;
    // A bold line is a heading, unless the text above it is already partly bold.
    if this.bullet || last.in_contents || (last.bold != this.bold && !last.partly_bold) {
        return false;
    }
    // How the left edges fit together, and the width that was available.
    let (left, fits) = if near(this.u0, last.u0) {
        (last.u0, true)
    } else if near(middle(this), middle(last)) {
        // Centred lines share their middle, and the widest one shows how much room there is.
        let widest = part.iter().map(|&i| rows[i].u1 - rows[i].u0).fold(this.u1 - this.u0, f32::max);
        (right - widest.max((right - middle(last)) * 2.0), true)
    } else if near(this.u1, last.u1) && near(this.u1, right) && part.iter().all(|&i| near(rows[i].u1, right)) {
        (last.u0.min(this.u0), true)
    } else if part.len() == 1 {
        // The first line is often indented, or stands out when it begins with a bullet or number.
        let indent = first.u0 - this.u0;
        (this.u0.min(first.u0), (0.0..6.0 * size).contains(&indent) || (first.bullet && indent > -5.0 * size))
    } else {
        (last.u0, false)
    };
    if !fits || right - left < MIN_WRAP_WIDTH * size {
        return false;
    }
    // A line that had room for the first word of the next one was ended on purpose.
    let centred = !near(this.u0, last.u0) && near(middle(this), middle(last));
    let used = if centred { last.u1 - last.u0 } else { last.u1 - left };
    used + last.space + this.word > right - left - 0.2 * size
}

/// `column`: left and right edge of all text with the same direction.
fn make_block(lines: &[Line], rows: &[Row], members: Vec<usize>, column: (f32, f32)) -> TextBlock {
    let mut block = TextBlock::from_lines(members.iter().map(|&m| lines[rows[m].index].clone()).collect());
    let rows: Vec<&Row> = members.iter().map(|&m| &rows[m]).collect();
    let size = block.size;
    let near = |a: f32, b: f32| (a - b).abs() < 0.3 * size;
    let first = rows[0];
    if rows.len() == 1 {
        // A heading in the middle and a date at the right edge keep their place when they grow.
        let (left, right) = column;
        let middle = (first.u0 + first.u1) / 2.0;
        if first.u0 > left + 2.0 * size && near(middle, (left + right) / 2.0) {
            block.align = Align::Center;
        } else if first.u0 > left + 3.0 * size && near(first.u1, right) {
            block.align = Align::Right;
        }
        return block;
    }

    let rest = &rows[1..];
    let left = rest.iter().map(|r| r.u0).fold(f32::MAX, f32::min);
    let right = rows.iter().map(|r| r.u1).fold(f32::MIN, f32::max);
    let middle = |r: &Row| (r.u0 + r.u1) / 2.0;
    let straight_left = rest.iter().all(|r| near(r.u0, left));
    let (body, last) = (&rows[..rows.len() - 1], rows[rows.len() - 1]);
    block.align = if !straight_left && rows.iter().all(|r| near(middle(r), middle(first))) {
        Align::Center
    } else if !straight_left && rows.iter().all(|r| near(r.u1, right)) {
        Align::Right
    } else if body.iter().all(|r| (r.u1 - right).abs() < 0.12 * size) && (rows.len() > 2 || near(last.u1, right)) {
        Align::Justify
    } else if near(first.u0, left) && rows.len() == 2 && near(middle(first), middle(last)) && !near(last.u0, left) {
        Align::Center
    } else {
        Align::Left
    };
    let left = if matches!(block.align, Align::Left | Align::Justify) { left } else { left.min(first.u0) };
    block.left = left - first.u0;
    block.right = right - first.u0;
    block.indent = if matches!(block.align, Align::Left | Align::Justify) { first.u0 - left } else { 0.0 };
    block.pitch = (first.v - last.v) / (rows.len() - 1) as f32;
    block.wraps = true;
    block
}
