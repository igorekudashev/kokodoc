//! Positions follow paragraph boundaries, not page numbers. A soft wrap has one
//! text position with two possible visual affinities.
use super::{
    Align, Book, Paragraph, Style,
    flow::Order,
    layout::{Page, Row},
};
use crate::{
    objects::Look,
    pages::{PageId, PageKey},
    session::{Command, Session},
};
use kokodoc_mupdf::{Point, Rect};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Place,
    Extend,
    Word,
    Paragraph,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Character,
    Word,
    Line,
    LineEdge,
    Paragraph,
    Document,
    Page,
    Cell,
}

pub enum Styling {
    Family(String),
    Size(f32),
    Color([u8; 3]),
    Bold(bool),
    Italic(bool),
    Underline(bool),
    ToggleBold,
    ToggleItalic,
    ToggleUnderline,
    Align(Align),
}

/// Sent in order to the document worker, including when a previous key is still being laid out.
pub enum Input {
    Point(PageId, Point, Pick),
    Move { by: Movement, forward: bool, extend: bool },
    SelectAll,
    Copy { cut: bool, done: Box<dyn FnOnce(String) + Send> },
    Type(String),
    Paste(String),
    Paragraph,
    LineBreak,
    PageBreak,
    Delete { forward: bool, word: bool },
    Format(Styling),
}

impl Input {
    pub(super) fn changes(&self) -> bool {
        matches!(self, Self::Move { by: Movement::Cell, .. })
            || !matches!(self, Self::Point(..) | Self::Move { .. } | Self::SelectAll | Self::Copy { cut: false, .. })
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Pos {
    pub index: usize,
    pub byte: usize,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub anchor: Pos,
    pub head: Pos,
    // At a soft wrap, draw at the end of the preceding line.
    pub trailing: bool,
}

impl Selection {
    pub fn collapsed(pos: Pos) -> Self {
        Self { head: pos, anchor: pos, trailing: false }
    }
    pub fn bounds(self) -> (Pos, Pos) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }
    pub fn marked(self) -> bool {
        self.anchor != self.head
    }
}

#[derive(Default)]
pub(super) struct Cursor {
    pub reveal: bool,
    pub selection: Selection,
    pub typing: Option<Style>,
    column: Option<f32>,
}

/// A small snapshot shared with the view. Selection rectangles are only requested
/// for visible pages. Even Select All does not construct a document-sized string.
pub struct CaretView {
    pub reveal: bool,
    pub page: usize,
    pub key: PageKey,
    pub area: Rect,
    pub look: Look,
    pub underline: bool,
    pub align: Align,
    pub marked: bool,
    order: Arc<Order>,
    selection: Selection,
}

impl Session {
    pub fn word_input(&self, input: Input) {
        if self.is_docx() {
            self.shared().send(Command::Word(input));
        }
    }

    pub fn word_caret(&self) -> Option<Arc<CaretView>> {
        self.shared().word.as_ref()?.caret.lock().clone()
    }

    pub fn word_highlights(&self, key: PageKey, caret: &CaretView) -> Vec<Rect> {
        let mut out = Vec::new();
        if caret.marked
            && let Some(page) = self.shared().word.as_ref().and_then(|w| w.page(key))
        {
            let (a, b) = caret.selection.bounds();
            for piece in &page.pieces {
                let p = &piece.p;
                let Some(i) = caret.order.index(p.id) else { continue };
                if i < a.index || i > b.index || p.format.frame.is_some() {
                    continue;
                }
                let from = if i == a.index { a.byte } else { 0 };
                let to = if i == b.index { b.byte } else { p.text.len() + 1 };
                for (_, r, base) in piece.lines() {
                    if r.inline.is_some() || to <= r.bytes.start {
                        continue;
                    }
                    let line = r.content(p);
                    let end = r.bytes.end + usize::from(r.bytes.end == p.text.len());
                    if from >= end {
                        continue;
                    }
                    let x = r.x_at(p, from);
                    let right = r.x_at(p, to) + if to > line.end && end > line.end { r.size * 0.36 } else { 0. };
                    if right > x {
                        out.push(Rect::new(base.x + x, base.y - r.size * 0.89, base.x + right, base.y + r.size * 0.25));
                    }
                }
            }
        }
        out
    }

    pub fn word_has_objects(&self, key: PageKey) -> bool {
        self.shared().word.as_ref().and_then(|w| w.page(key)).is_some_and(|page| {
            page.pieces
                .iter()
                .any(|piece| piece.p.id != usize::MAX && (!piece.p.images.is_empty() || piece.p.format.frame.is_some()))
        })
    }

    pub fn word_is_frame(&self, key: PageKey, index: usize) -> bool {
        self.shared().word.as_ref().and_then(|w| w.page(key)).is_some_and(|p| {
            p.groups(crate::objects::Grouping::Paragraphs).get(index).is_some_and(|v| v.p.format.frame.is_some())
        })
    }
}

impl Row {
    fn line_end(&self, p: &Paragraph) -> usize {
        // End stops before the word separator hidden by a soft wrap.
        let mut end = self.content(p).end;
        if end == self.bytes.end && end < p.text.len() && p.text[self.bytes.clone()].ends_with(' ') {
            end -= 1;
        }
        end
    }

    fn x_at(&self, p: &Paragraph, byte: usize) -> f32 {
        if byte <= self.bytes.start {
            return 0.;
        }
        let mut pos = self.bytes.start;
        let mut at = 0.;
        self.visit(p, |_, c, _, right| {
            pos += c.len_utf8();
            if pos <= byte {
                at = right
            }
        });
        at
    }

    fn nearest(&self, p: &Paragraph, x: f32) -> usize {
        let mut pos = self.bytes.start;
        self.visit(p, |_, c, left, right| {
            if x >= (left + right) * 0.5 {
                pos += c.len_utf8();
            }
        });
        pos.min(self.line_end(p))
    }
}

impl Paragraph {
    pub(super) fn at_byte(&self, byte: usize) -> Option<&super::Run> {
        self.runs.get(self.runs.partition_point(|r| r.bytes.end <= byte))
    }

    fn row_index(&self, byte: usize, trailing: bool) -> usize {
        let i = self.rows.partition_point(|r| r.bytes.start <= byte).saturating_sub(1);
        if trailing
            && i > 0
            && self.rows[i].bytes.start == byte
            && self.rows[i - 1].content(self).end == byte
            && self.rows[i - 1].inline.is_none()
        {
            return i - 1;
        }
        i
    }
}

impl Book {
    pub(super) fn edge(&self, last: bool) -> Pos {
        let mut indices = (0..self.order.ids.len()).filter(|&i| self.at(i).format.frame.is_none());
        let index = if last { indices.next_back() } else { indices.next() }.unwrap_or(0);
        Pos { index, byte: if last { self.at(index).text.len() } else { 0 } }
    }

    fn neighbour(&self, index: usize, forward: bool) -> Option<usize> {
        let valid = |i: &usize| self.at(*i).format.frame.is_none();
        if forward { (index + 1..self.order.ids.len()).find(valid) } else { (0..index).rev().find(valid) }
    }

    pub(super) fn step(&self, pos: Pos, forward: bool, word: bool) -> Pos {
        let Pos { index, byte } = pos;
        let text = &self.at(index).text;
        if forward && byte == text.len() || !forward && byte == 0 {
            return self
                .neighbour(index, forward)
                .map_or(pos, |index| Pos { index, byte: if forward { 0 } else { self.at(index).text.len() } });
        }
        let mut b = byte;
        if forward {
            let mut letters = text[byte..].chars().peekable();
            if word {
                let class = letters.peek().map(|&c| kind(c));
                while let Some(c) = letters.next_if(|&c| Some(kind(c)) == class) {
                    b += c.len_utf8();
                }
                while let Some(c) = letters.next_if(|c| c.is_whitespace()) {
                    b += c.len_utf8();
                }
            } else if let Some(c) = letters.next() {
                b += c.len_utf8();
            }
        } else {
            let mut letters = text[..byte].chars().rev().peekable();
            if word {
                while let Some(c) = letters.next_if(|c| c.is_whitespace()) {
                    b -= c.len_utf8();
                }
                let class = letters.peek().map(|&c| kind(c));
                while let Some(c) = letters.next_if(|&c| Some(kind(c)) == class) {
                    b -= c.len_utf8();
                }
            } else if let Some(c) = letters.next() {
                b -= c.len_utf8();
            }
        }
        Pos { index, byte: b }
    }

    pub(super) fn selected_text(&self, s: Selection) -> String {
        let mut result = String::new();
        let (a, b) = s.bounds();
        let mut last = None;
        for i in a.index..=b.index {
            let p = self.at(i);
            if p.format.frame.is_some() {
                continue;
            }
            if let Some(scope) = last {
                result.push_str(if scope != 0 && p.scope != 0 && p.scope != scope { "\t" } else { "\r\n" })
            }
            last = Some(p.scope);
            let start = if i == a.index { a.byte } else { 0 };
            let end = if i == b.index { b.byte } else { p.text.len() };
            result.push_str(&p.text[start..end].replace(['\n', '\x0c'], "\r\n"));
        }
        result
    }
}

fn kind(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

pub(super) struct Layout<'a> {
    pub book: &'a Book,
    pub pages: &'a [Arc<Page>],
    pub first: &'a [usize],
}

impl Layout<'_> {
    fn locate(&self, s: Selection) -> Option<(usize, usize, Point)> {
        let pos = s.head;
        let p = self.book.at(pos.index);
        let row = p.row_index(pos.byte, s.trailing);
        let start = *self.first.get(p.id)?;
        for (page, layout) in self.pages.iter().enumerate().skip(start) {
            let part = layout.pieces.iter().find(|piece| piece.p.id == p.id)?;
            if part.rows.contains(&row) {
                let (_, r, base) = part.lines().nth(row - part.rows.start)?;
                return Some((page, row, Point::new(base.x + r.x_at(p, pos.byte), base.y)));
            }
        }
        None
    }

    fn pivot(&self, page: usize, at: Point) -> Option<(Pos, bool)> {
        let mut nearest = None;
        let mut distance = f32::INFINITY;
        for piece in &self.pages.get(page)?.pieces {
            let p = &piece.p;
            if p.format.frame.is_some() {
                continue;
            }
            let Some(index) = self.book.order.index(p.id) else { continue };
            let dx = (piece.at.x - at.x).max(at.x - piece.at.x - p.width).max(0.);
            for (_, r, base) in piece.lines() {
                let dy = (base.y - r.size * 0.32 - at.y).abs();
                let d = dy * dy + dx * dx + if r.inline.is_some() { 1e5 } else { 0. };
                if d < distance {
                    nearest = Some((index, p, r, base.x));
                    distance = d;
                }
            }
        }
        let (index, p, r, x) = nearest?;
        let byte = r.nearest(p, at.x - x);
        Some((Pos { index, byte }, byte == r.bytes.end))
    }

    pub fn click(&self, cursor: &mut Cursor, page: usize, point: Point, pick: Pick) {
        let Some((pos, trailing)) = self.pivot(page, point) else { return };
        cursor.reset();
        let s = &mut cursor.selection;
        s.head = pos;
        s.trailing = trailing;
        if pick != Pick::Extend {
            s.anchor = pos;
        }
        let text = &self.book.at(pos.index).text;
        match pick {
            Pick::Word if !text.is_empty() => {
                let at = if pos.byte == text.len() { text.char_indices().next_back().unwrap().0 } else { pos.byte };
                let class = kind(text[at..].chars().next().unwrap());
                s.anchor.byte =
                    at - text[..at].chars().rev().take_while(|&c| kind(c) == class).map(char::len_utf8).sum::<usize>();
                s.head.byte =
                    at + text[at..].chars().take_while(|&c| kind(c) == class).map(char::len_utf8).sum::<usize>();
            }
            Pick::Paragraph => {
                s.anchor.byte = 0;
                s.head.byte = text.len();
            }
            _ => {}
        }
    }

    pub fn navigate(&self, cursor: &mut Cursor, by: Movement, forward: bool, extend: bool) {
        let book = self.book;
        let s = cursor.selection;
        let here = s.head;
        let p = book.at(here.index);
        let mut trailing = false;
        cursor.typing = None;
        if !matches!(by, Movement::Line | Movement::Page) {
            cursor.column = None;
        }
        let pos = match by {
            Movement::Document => book.edge(forward),
            Movement::Character | Movement::Word => {
                if !extend && s.marked() {
                    if forward { s.bounds().1 } else { s.bounds().0 }
                } else {
                    book.step(here, forward, by == Movement::Word)
                }
            }
            Movement::Paragraph => {
                if !forward && here.byte > 0 {
                    Pos { byte: 0, ..here }
                } else {
                    book.neighbour(here.index, forward)
                        .map_or_else(|| book.edge(forward), |index| Pos { index, byte: 0 })
                }
            }
            Movement::Cell => {
                let mut i = here.index;
                while let Some(next) = book.neighbour(i, forward) {
                    i = next;
                    if book.at(i).scope != p.scope {
                        break;
                    }
                }
                if book.at(i).scope == p.scope {
                    return;
                }
                Pos { index: i, byte: 0 }
            }
            Movement::LineEdge => {
                let row = &p.rows[p.row_index(here.byte, s.trailing)];
                trailing = forward;
                Pos { byte: if forward { row.line_end(p) } else { row.bytes.start }, ..here }
            }
            Movement::Line | Movement::Page => {
                let Some((page, row, base)) = self.locate(s) else { return };
                let x = *cursor.column.get_or_insert(base.x);
                if by == Movement::Page {
                    let to = if forward { page + 1 } else { page.saturating_sub(1) };
                    if let Some((pos, end)) = self.pivot(to, Point::new(x, base.y)) {
                        trailing = end;
                        pos
                    } else {
                        book.edge(forward)
                    }
                } else {
                    let mut i = here.index;
                    let mut n = row;
                    loop {
                        if forward && n + 1 < book.at(i).rows.len() {
                            n += 1;
                        } else if !forward && n > 0 {
                            n -= 1;
                        } else if let Some(next) = book.neighbour(i, forward) {
                            i = next;
                            n = if forward { 0 } else { book.at(i).rows.len() - 1 };
                        } else {
                            break book.edge(forward);
                        }
                        let part = book.at(i);
                        let row = &part.rows[n];
                        if row.inline.is_some() {
                            continue;
                        }
                        let start = Pos { index: i, byte: row.bytes.start };
                        let Some((_, _, origin)) = self.locate(Selection::collapsed(start)) else { break start };
                        let byte = row.nearest(part, x - origin.x);
                        trailing = byte == row.bytes.end;
                        break Pos { index: i, byte };
                    }
                }
            }
        };
        cursor.selection.head = pos;
        cursor.selection.trailing = trailing;
        if !extend {
            cursor.selection.anchor = pos;
        }
    }

    pub fn view(&self, cursor: &Cursor, keys: &[crate::pages::PageEntry]) -> Option<CaretView> {
        let s = cursor.selection;
        let p = self.book.at(s.head.index);
        if p.format.frame.is_some() {
            return None;
        }
        let (page, row, base) = self.locate(s)?;
        let size = p.rows[row].size.max(1.);
        let style = cursor.style(self.book);
        Some(CaretView {
            reveal: cursor.reveal,
            page,
            key: keys.get(page)?.key,
            area: Rect::new(base.x, base.y - size * 0.88, base.x, base.y + size * 0.22),
            look: style.look(),
            underline: style.underline,
            align: p.format.align,
            marked: s.marked(),
            order: self.book.order.clone(),
            selection: s,
        })
    }
}

impl Cursor {
    pub fn reset(&mut self) {
        self.typing = None;
        self.column = None;
    }
    pub fn style<'a>(&'a self, book: &'a Book) -> &'a Style {
        let pos = self.selection.bounds().0;
        let p = book.at(pos.index);
        let byte = if self.selection.marked() { pos.byte } else { pos.byte.saturating_sub(1) };
        self.typing.as_ref().or_else(|| p.at_byte(byte).or_else(|| p.runs.last()).map(|r| &r.style)).unwrap_or(&p.base)
    }
}
