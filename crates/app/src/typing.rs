//! Text that is being edited on a page: characters, caret, selection and their history. Nothing here draws or
//! talks to the document; [`crate::edit`] does that.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use kokodoc_engine::content::fonts::face_id;
use kokodoc_engine::content::{Align, FaceId};
use kokodoc_engine::objects::{Draft, EditChar, Shape, Text, TextEdit, TextLine, TextTarget};
use kokodoc_engine::pages::PageId;
use kokodoc_engine::pdf::Point;
use kokodoc_engine::pdf::sysfont::system_fonts;

/// Look of characters as the user sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Attributes {
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub size: f32,
    pub color: [u8; 3],
}

impl Default for Attributes {
    fn default() -> Self {
        Self { family: "Arial".into(), bold: false, italic: false, size: 12.0, color: [0; 3] }
    }
}

impl Attributes {
    /// The installed font that fits, or a similar one.
    pub fn face(&self) -> Option<FaceId> {
        let fonts = system_fonts();
        let face = fonts.find_in_family(&self.family, self.bold, self.italic);
        face.or_else(|| fonts.find_similar(false, false, self.bold, self.italic)).map(face_id)
    }
}

/// A change of some attributes; the others stay as they are.
#[derive(Clone, Debug, PartialEq)]
pub enum StyleChange {
    Family(String),
    Size(f32),
    Bold(bool),
    Italic(bool),
    Color([u8; 3]),
}

impl StyleChange {
    pub fn apply(&self, to: &mut Attributes) {
        match self {
            Self::Family(family) => to.family = family.clone(),
            Self::Size(size) => to.size = *size,
            Self::Bold(on) => to.bold = *on,
            Self::Italic(on) => to.italic = *on,
            Self::Color(color) => to.color = *color,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Char,
    Word,
    /// To the edge of the line.
    Line,
    /// To the beginning or end of the text.
    All,
}

#[derive(Clone)]
struct State {
    chars: Vec<EditChar>,
    shape: Shape,
    caret: usize,
    anchor: usize,
}

/// What the last change was: typing on joins the same step of the history.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Insert,
    Delete,
    Other,
}

pub struct Typing<T = TextTarget> {
    pub page: PageId,
    pub target: T,
    /// The text before the change; `None` for new text.
    original: Option<Arc<Text>>,
    /// Look of new text.
    base: Attributes,
    chars: Vec<EditChar>,
    shape: Shape,
    caret: usize,
    /// The other end of the selection.
    anchor: usize,
    /// Chosen without a selection: the next typed characters look like this.
    next: Option<Attributes>,
    /// Positions of the characters as they are on the page right now, and the version they belong to.
    lines: Vec<TextLine>,
    lines_offset: Point,
    shown: u64,
    /// The last version of whatever was typed before.
    first: u64,
    /// Latest version, and the carets of versions that are not on the page yet.
    version: u64,
    carets: VecDeque<(u64, usize, usize)>,
    /// The page does not have the latest version yet.
    unsent: bool,
    /// Horizontal position that moving up and down tries to keep.
    column: Option<f32>,
    past: Vec<State>,
    future: Vec<State>,
    last: Option<(Kind, f64)>,
    pub changed: bool,
    pub problem: Option<String>,
    pub missing: Vec<char>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Typing {
    /// Edits an existing text.
    pub fn existing(page: PageId, target: TextTarget, text: Arc<Text>, caret: usize, version: u64) -> Self {
        let char = |(i, &c)| EditChar { c, keep: Some(i), like: Some(i), face: None, size: None, color: None };
        let mut typing = Self::new(page, target, Attributes::default(), text.shape, version);
        typing.chars = text.chars.iter().enumerate().map(char).collect();
        typing.lines = text.lines.clone();
        typing.original = Some(text);
        typing.caret = caret.min(typing.chars.len());
        typing.anchor = typing.caret;
        typing
    }

    /// Origin in the coordinate system of the last layout. Movement since then is applied to the entire frame.
    pub fn layout_origin(&self) -> Point {
        let start = match (&self.original, &self.target) {
            (Some(text), _) if !text.lines.is_empty() => text.lines[0].origin,
            (_, TextTarget::New { at }) => *at,
            _ => Point::default(),
        };
        Point::new(start.x + self.lines_offset.x, start.y + self.lines_offset.y)
    }

    /// The next version for a PDF or DOCX document, if there is one.
    pub fn take_request(&mut self) -> Option<(TextEdit, u64)> {
        let version = self.next_version()?;
        let edit =
            TextEdit { page: self.page, target: self.target.clone(), chars: self.chars.clone(), shape: self.shape };
        Some((edit, version))
    }
}

impl Typing<u32> {
    /// A diagram owns its label styles and character runs. The shared editor only needs
    /// the text, positions and shape ID. No PDF text target is created for a label.
    pub fn label(page: PageId, s: &kokodoc_engine::vsdx::Shape, version: u64) -> Self {
        let f = s.font();
        let [_, r, g, b] = f.color.to_be_bytes();
        let base =
            Attributes { family: f.name.clone(), size: f.size, bold: f.bold, italic: f.italic, color: [r, g, b] };
        let shape = Shape {
            offset: Point::default(),
            left: 0.,
            right: s.size.x,
            wraps: true,
            pitch: f.size * 1.2,
            align: match s.alignment() {
                0 => Align::Left,
                2 => Align::Right,
                _ => Align::Center,
            },
        };
        let mut t = Self::new(page, s.id, base, shape, version);
        t.chars = s
            .text()
            .chars()
            .map(|c| EditChar { c, keep: None, like: None, face: None, size: None, color: None })
            .collect();
        t.select(0..usize::MAX);
        t.prepare();
        t
    }

    pub fn matches(&self, text: &str) -> bool {
        self.chars.iter().map(|c| c.c).eq(text.chars())
    }
    pub fn text(&self) -> String {
        self.chars.iter().map(|c| c.c).collect()
    }
}

impl<T> Typing<T> {
    /// Begins a new text at a place on the page. Versions are counted on from `version`.
    pub fn new(page: PageId, target: T, base: Attributes, shape: Shape, version: u64) -> Self {
        Self {
            page,
            target,
            original: None,
            base,
            chars: Vec::new(),
            shape,
            caret: 0,
            anchor: 0,
            next: None,
            lines: Vec::new(),
            lines_offset: shape.offset,
            shown: version,
            first: version,
            version,
            carets: VecDeque::new(),
            unsent: false,
            column: None,
            past: Vec::new(),
            future: Vec::new(),
            last: None,
            changed: false,
            problem: None,
            missing: Vec::new(),
        }
    }

    pub fn is_new(&self) -> bool {
        self.original.is_none()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    pub fn base(&self) -> &Attributes {
        &self.base
    }

    pub fn lines(&self) -> &[TextLine] {
        &self.lines
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// How far the text has been moved since the lines were laid out.
    pub fn ahead(&self) -> Point {
        Point::new(self.shape.offset.x - self.lines_offset.x, self.shape.offset.y - self.lines_offset.y)
    }

    /// Maps the pointer back to the last layout while a newer one is being prepared.
    pub fn in_layout(&self, p: Point) -> Point {
        let ahead = self.ahead();
        Point::new(p.x - ahead.x, p.y - ahead.y)
    }

    // ---- versions ----

    /// The document has answered at least once.
    pub fn is_known(&self) -> bool {
        self.shown > self.first
    }

    /// Lets the document get ready for changes before there are any.
    pub fn prepare(&mut self) {
        self.unsent = true;
    }

    pub fn next_version(&mut self) -> Option<u64> {
        if !std::mem::take(&mut self.unsent) {
            return None;
        }
        self.version += 1;
        self.carets.push_back((self.version, self.caret, self.anchor));
        Some(self.version)
    }

    /// Takes over the positions of a version that is on the page now.
    pub fn receive(&mut self, draft: &Draft) {
        if draft.number <= self.shown || draft.number > self.version {
            return;
        }
        self.shown = draft.number;
        if draft.problem.is_none() {
            self.lines = draft.lines.clone();
            self.lines_offset = draft.offset;
        }
        self.problem = draft.problem.clone();
        self.missing = draft.missing.clone();
        self.carets.retain(|(number, ..)| *number >= draft.number);
    }

    /// Caret and other end of the selection in the version on the page.
    fn visible_caret(&self) -> (usize, usize) {
        match self.carets.front() {
            Some(&(number, caret, anchor)) if number == self.shown && self.shown != self.version => (caret, anchor),
            _ => (self.caret, self.anchor),
        }
    }

    // ---- positions ----

    fn line_of(&self, index: usize) -> Option<usize> {
        self.lines.iter().rposition(|l| l.chars.start <= index).or((!self.lines.is_empty()).then_some(0))
    }

    /// Line and distance along it of a place between two characters.
    fn locate(&self, index: usize) -> Option<(&TextLine, f32)> {
        let line = &self.lines[self.line_of(index)?];
        let at = index.saturating_sub(line.chars.start).min(line.edges.len() - 1);
        Some((line, line.edges[at]))
    }

    /// Foot and head of the caret on the page.
    pub fn caret_shape(&self) -> Option<(Point, Point)> {
        let (line, x) = self.locate(self.visible_caret().0)?;
        Some((line.at(x, line.descent), line.at(x, line.ascent)))
    }

    /// Parts of lines that are selected.
    pub fn selection_shapes(&self) -> Vec<kokodoc_engine::pdf::Quad> {
        let (caret, anchor) = self.visible_caret();
        let range = caret.min(anchor)..caret.max(anchor);
        let mut quads = Vec::new();
        for line in &self.lines {
            let (start, end) = (range.start.max(line.chars.start), range.end.min(line.chars.end));
            if start < end {
                let edge = |i: usize| line.edges[(i - line.chars.start).min(line.edges.len() - 1)];
                quads.push(line.quad(edge(start), edge(end)));
            }
        }
        quads
    }

    /// Place between two characters closest to a point on the page.
    pub fn index_at(&self, p: Point) -> usize {
        let p = self.in_layout(p);
        let distance = |line: &TextLine| {
            let y = line.to_local(p).y;
            (y - line.ascent).max(line.descent - y).max(0.0)
        };
        let nearest = self.lines.iter().min_by(|a, b| distance(a).total_cmp(&distance(b)));
        nearest.map_or(0, |line| self.index_in(line, line.to_local(p).x))
    }

    fn index_in(&self, line: &TextLine, x: f32) -> usize {
        let nearest =
            (0..line.edges.len()).min_by(|&a, &b| (line.edges[a] - x).abs().total_cmp(&(line.edges[b] - x).abs()));
        (line.chars.start + nearest.unwrap_or(0)).min(self.end_of(line))
    }

    /// Last place of a line: in front of the space or line break that leads to the next one.
    fn end_of(&self, line: &TextLine) -> usize {
        let end = line.chars.end;
        let last = if end > line.chars.start { self.chars.get(end - 1) } else { None };
        match last {
            Some(c) if c.c == '\n' || (c.c.is_whitespace() && end < self.chars.len()) => end - 1,
            _ => end.min(self.chars.len()),
        }
    }

    // ---- caret and selection ----

    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    pub fn selected_text(&self) -> String {
        self.chars[self.selection()].iter().map(|c| c.c).collect()
    }

    pub fn place_caret(&mut self, index: usize, extend: bool) {
        self.caret = index.min(self.chars.len());
        if !extend {
            self.anchor = self.caret;
        }
        self.column = None;
        self.next = None;
        self.last = None;
    }

    pub fn select(&mut self, range: Range<usize>) {
        self.place_caret(range.start, false);
        self.place_caret(range.end, true);
    }

    /// The word around a place.
    pub fn word_at(&self, index: usize) -> Range<usize> {
        let index = index.min(self.chars.len().saturating_sub(1));
        let Some(kind) = self.chars.get(index).map(|c| is_word(c.c)) else { return 0..0 };
        let same = |c: &&EditChar| is_word(c.c) == kind && c.c != '\n';
        let start = index - self.chars[..index].iter().rev().take_while(same).count();
        start..index + self.chars[index..].iter().take_while(same).count()
    }

    /// The line around a place, as it is on the page.
    pub fn line_at(&self, index: usize) -> Range<usize> {
        self.line_of(index).map_or(0..0, |l| self.lines[l].chars.start..self.end_of(&self.lines[l]))
    }

    /// Where a movement from the caret leads.
    fn destination(&self, step: Step, forward: bool) -> usize {
        let (caret, count) = (self.caret, self.chars.len());
        match step {
            Step::Char if forward => (caret + 1).min(count),
            Step::Char => caret.saturating_sub(1),
            Step::All => {
                if forward {
                    count
                } else {
                    0
                }
            }
            Step::Line => {
                let line = self.line_at(caret);
                if forward { line.end } else { line.start }
            }
            Step::Word if forward => {
                let rest = &self.chars[caret..];
                let word = rest.iter().take_while(|c| is_word(c.c)).count();
                let gap = rest[word..].iter().take_while(|c| !is_word(c.c)).count();
                caret + if word + gap == 0 { usize::from(caret < count) } else { word + gap }
            }
            Step::Word => {
                let before = &self.chars[..caret];
                let gap = before.iter().rev().take_while(|c| !is_word(c.c)).count();
                let word = before[..caret - gap].iter().rev().take_while(|c| is_word(c.c)).count();
                caret - gap - word
            }
        }
    }

    pub fn step(&mut self, step: Step, forward: bool, extend: bool) {
        // Without Shift a selection collapses to the side of the arrow.
        let index = if self.has_selection() && !extend && step == Step::Char {
            if forward { self.selection().end } else { self.selection().start }
        } else {
            self.destination(step, forward)
        };
        self.place_caret(index, extend);
    }

    /// Moves to the line above or below.
    pub fn step_line(&mut self, down: bool, extend: bool) {
        let Some(line) = self.line_of(self.caret) else { return };
        let x = self.column.or(self.locate(self.caret).map(|(_, x)| x)).unwrap_or(0.0);
        let next = if down { line + 1 } else { line.wrapping_sub(1) };
        let index = match self.lines.get(next) {
            Some(other) => {
                // Lines can begin at different places.
                let start = self.lines[line].at(x, 0.0);
                self.index_in(other, other.to_local(start).x)
            }
            None => {
                if down {
                    self.chars.len()
                } else {
                    0
                }
            }
        };
        self.place_caret(index, extend);
        self.column = Some(x);
    }

    // ---- changes ----

    fn remember(&mut self, kind: Kind, now: f64) {
        let joins = kind != Kind::Other && self.last.is_some_and(|(k, at)| k == kind && now - at < 1.0);
        if !joins {
            let (chars, shape) = (self.chars.clone(), self.shape);
            self.past.push(State { chars, shape, caret: self.caret, anchor: self.anchor });
        }
        self.future.clear();
        self.last = Some((kind, now));
        self.changed = true;
        self.unsent = true;
        self.column = None;
    }

    pub fn can_travel(&self, forward: bool) -> bool {
        !if forward { &self.future } else { &self.past }.is_empty()
    }

    /// Goes back or forward in the history of this text. `false`: there is nothing to go to.
    pub fn travel(&mut self, forward: bool) -> bool {
        let (from, to) = if forward { (&mut self.future, &mut self.past) } else { (&mut self.past, &mut self.future) };
        let Some(state) = from.pop() else { return false };
        to.push(State {
            chars: std::mem::take(&mut self.chars),
            shape: self.shape,
            caret: self.caret,
            anchor: self.anchor,
        });
        (self.chars, self.shape, self.caret, self.anchor) = (state.chars, state.shape, state.caret, state.anchor);
        self.last = None;
        self.unsent = true;
        self.next = None;
        true
    }

    /// Look of a character.
    fn attributes_of(&self, char: &EditChar) -> Attributes {
        let original = self.original.as_ref();
        let look = original.zip(char.like).map(|(t, i)| &t.looks[t.looks_of[i.min(t.looks_of.len() - 1)]]);
        let mut result = look.map_or_else(
            || self.base.clone(),
            |l| Attributes { family: l.family.clone(), bold: l.bold, italic: l.italic, size: l.size, color: l.color },
        );
        if let Some(face) = char.face {
            let face = &system_fonts().faces()[face];
            result = Attributes { family: face.family.clone(), bold: face.bold, italic: face.italic, ..result };
        }
        result.size = char.size.unwrap_or(result.size);
        result.color = char.color.unwrap_or(result.color);
        result
    }

    /// Look of the selected characters, or of what would be typed next.
    pub fn attributes(&self) -> Attributes {
        if let Some(next) = &self.next {
            return next.clone();
        }
        let index = if self.has_selection() { self.selection().start } else { self.caret.saturating_sub(1) };
        self.chars.get(index).map_or_else(|| self.base.clone(), |c| self.attributes_of(c))
    }

    fn blank(&self, c: char) -> EditChar {
        let a = &self.base;
        EditChar { c, keep: None, like: None, face: a.face(), size: Some(a.size), color: Some(a.color) }
    }

    /// A new character at the caret: it looks like its left neighbour.
    fn typed(&self, c: char, at: usize) -> EditChar {
        let neighbour =
            self.chars[..at].last().filter(|n| n.c != '\n').or(self.chars.get(at)).or(self.chars[..at].last());
        let mut new = neighbour.map_or_else(|| self.blank(c), |n| EditChar { c, keep: None, ..n.clone() });
        if let Some(next) = &self.next {
            self.restyle(&mut new, |a| *a = next.clone());
        }
        new
    }

    /// Changes attributes; those that stay the same keep the original font of the page.
    fn restyle(&self, char: &mut EditChar, change: impl FnOnce(&mut Attributes)) {
        let old = self.attributes_of(char);
        let mut new = old.clone();
        change(&mut new);
        if (&new.family, new.bold, new.italic) != (&old.family, old.bold, old.italic) {
            char.face = new.face();
        }
        if new.size != old.size {
            char.size = Some(new.size);
        }
        if new.color != old.color {
            char.color = Some(new.color);
        }
    }

    /// Changes the look of the selection, or of what is typed next. In an empty text it applies to all of it.
    pub fn change_style(&mut self, change: &StyleChange, now: f64) {
        if self.chars.is_empty() {
            change.apply(&mut self.base);
            return;
        }
        if !self.has_selection() {
            let mut next = self.attributes();
            change.apply(&mut next);
            self.next = Some(next);
            return;
        }
        self.remember(Kind::Other, now);
        for i in self.selection() {
            let mut char = self.chars[i].clone();
            self.restyle(&mut char, |a| change.apply(a));
            self.chars[i] = char;
        }
    }

    pub fn insert(&mut self, text: &str, now: f64) {
        let clean: Vec<char> = text.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || !c.is_control()).collect();
        if clean.is_empty() {
            return;
        }
        let single = clean.len() == 1 && !self.has_selection();
        self.remember(if single { Kind::Insert } else { Kind::Other }, now);
        let range = self.selection();
        // New text takes over the look of what it replaces.
        let model = if range.is_empty() { self.typed(' ', range.start) } else { self.chars[range.start].clone() };
        let count = clean.len();
        let new = clean.into_iter().map(|c| EditChar { c, keep: None, ..model.clone() });
        self.chars.splice(range.clone(), new);
        self.caret = range.start + count;
        self.anchor = self.caret;
    }

    /// Deletes the selection, or what lies between the caret and the end of a step.
    pub fn delete(&mut self, step: Step, forward: bool, now: f64) {
        let range = if self.has_selection() {
            self.selection()
        } else {
            let other = self.destination(step, forward);
            self.caret.min(other)..self.caret.max(other)
        };
        if range.is_empty() {
            return;
        }
        self.remember(if self.has_selection() { Kind::Other } else { Kind::Delete }, now);
        self.chars.drain(range.clone());
        self.caret = range.start;
        self.anchor = self.caret;
    }

    pub fn clear(&mut self, now: f64) {
        self.select(0..self.chars.len());
        self.delete(Step::All, true, now);
    }

    /// Changes the arrangement. While something is dragged, all changes are one step.
    pub fn change_shape(&mut self, shape: Shape, first: bool, now: f64) {
        if shape != self.shape {
            if first {
                self.remember(Kind::Other, now);
            }
            self.shape = shape;
            (self.changed, self.unsent) = (true, true);
        }
    }

    pub fn align(&mut self, align: Align, now: f64) {
        self.change_shape(Shape { align, ..self.shape }, true, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typing(text: &str) -> Typing {
        let shape = Shape {
            offset: Point::new(0.0, 0.0),
            align: Align::Left,
            left: 0.0,
            right: 0.0,
            wraps: false,
            pitch: 14.0,
        };
        let target = TextTarget::New { at: Point::new(0.0, 0.0) };
        let mut typing = Typing::new(PageId(1), target, Attributes::default(), shape, 0);
        typing.insert(text, 0.0);
        typing.last = None;
        // Every character is 10 wide, every line 14 high.
        let mut start = 0;
        for (number, line) in text.split_inclusive('\n').enumerate() {
            let count = line.chars().count();
            typing.lines.push(TextLine {
                chars: start..start + count,
                origin: Point::new(0.0, 14.0 * number as f32),
                dir: Point::new(1.0, 0.0),
                edges: (0..=count).map(|i| 10.0 * i as f32).collect(),
                ascent: 10.0,
                descent: -3.0,
            });
            start += count;
        }
        typing
    }

    fn text(typing: &Typing) -> String {
        typing.chars.iter().map(|c| c.c).collect()
    }

    #[test]
    fn caret_moves_by_characters_words_and_lines() {
        let mut t = typing("раз два, три\nчетыре");
        assert_eq!(t.caret, 19);
        t.step(Step::Word, false, false);
        assert_eq!(t.caret, 13);
        t.step(Step::Word, false, false);
        assert_eq!(t.caret, 9);
        t.step(Step::Line, false, false);
        t.step(Step::Word, true, true);
        assert_eq!((t.selection(), t.selected_text()), (0..4, "раз ".into()));
        t.step(Step::Char, true, false);
        assert_eq!((t.caret, t.has_selection()), (4, false));
        t.step(Step::Line, true, false);
        assert_eq!(t.caret, 12, "the end of a line is in front of the line break");
        t.step_line(true, false);
        assert_eq!(t.caret, 19, "a shorter line ends earlier");
        t.step_line(false, false);
        assert_eq!(t.caret, 12, "the column is remembered");
        assert_eq!(t.index_at(Point::new(23.0, 2.0)), 2);
        assert_eq!(t.index_at(Point::new(500.0, 100.0)), 19);
        assert_eq!((t.word_at(5), t.line_at(15)), (4..7, 13..19));
    }

    #[test]
    fn a_drag_moves_the_column_and_caret_together_even_before_the_reply() {
        let mut t = typing("first\nsecond");
        let offset = Point::new(120.0, 40.0);
        let shape = Shape { wraps: true, offset, ..t.shape() };
        t.change_shape(shape, true, 1.0);
        let point = Point::new(140.0, 54.0);
        let check = |t: &Typing| {
            assert_eq!(t.lines()[0].to_local(t.layout_origin()).x, 0.0);
            assert_eq!(t.index_at(point), 8);
        };
        check(&t);
        let (_, number) = t.take_request().unwrap();
        let mut lines = t.lines().to_vec();
        for line in &mut lines {
            line.origin.x += offset.x;
            line.origin.y += offset.y;
        }
        t.receive(&Draft { number, lines, offset, ..Draft::default() });
        check(&t);
    }

    #[test]
    fn history_groups_typed_characters() {
        let mut t = typing("");
        for (i, c) in "привет".chars().enumerate() {
            t.insert(&c.to_string(), 0.1 * i as f64);
        }
        t.insert("!", 5.0);
        t.delete(Step::Char, false, 5.2);
        t.delete(Step::Char, false, 5.3);
        assert_eq!(text(&t), "приве");
        for expected in ["привет!", "привет", ""] {
            assert!(t.travel(false));
            assert_eq!(text(&t), expected);
        }
        assert!(!t.travel(false));
        t.travel(true);
        assert_eq!(text(&t), "привет");
        t.select(0..3);
        t.insert("ку\r\n", 9.0);
        assert_eq!((text(&t).as_str(), t.caret), ("ку\nвет", 3));
        assert!(!t.travel(true), "a new change ends the undone future");
    }

    #[test]
    fn style_changes_apply_to_the_selection_or_to_what_comes_next() {
        let mut t = typing("абв");
        t.select(0..1);
        t.change_style(&StyleChange::Bold(true), 0.0);
        t.change_style(&StyleChange::Color([255, 0, 0]), 0.0);
        assert!(t.attributes().bold && t.attributes().color == [255, 0, 0]);
        t.place_caret(3, false);
        assert!(!t.attributes().bold);
        t.change_style(&StyleChange::Size(20.0), 0.0);
        t.insert("г", 0.0);
        t.insert("д", 0.0);
        assert_eq!(t.chars.iter().map(|c| c.size.unwrap()).collect::<Vec<_>>(), [12.0, 12.0, 12.0, 20.0, 20.0]);
    }

    #[test]
    fn the_caret_waits_for_its_text() {
        let mut t = typing("аб");
        t.unsent = true;
        let (_, first) = t.take_request().unwrap();
        t.insert("в", 3.0);
        let (_, second) = t.take_request().unwrap();
        assert!(t.take_request().is_none());
        let draft = |number| Draft { number, lines: t.lines.clone(), ..Draft::default() };
        let (one, two) = (draft(first), draft(second));
        t.receive(&one);
        assert_eq!(t.visible_caret().0, 2, "the new letter is not on the page yet");
        t.receive(&two);
        assert_eq!(t.visible_caret().0, 3);
        t.receive(&one);
        assert_eq!(t.shown, second, "versions that come too late are ignored");
    }
}
