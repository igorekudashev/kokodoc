//! Finding characters under the pointer and turning ranges of characters into shapes and text.

use std::ops::Range;

use kokodoc_engine::pdf::{PageText, Point, Quad, TextLine};

/// Position between two characters of a page. Ordered as a reader goes through the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Caret {
    pub page: usize,
    pub index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Where the selection was started; stays in place while it is extended.
    pub anchor: Caret,
    pub head: Caret,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn first(&self) -> Caret {
        self.anchor.min(self.head)
    }

    pub fn last(&self) -> Caret {
        self.anchor.max(self.head)
    }

    /// Selected characters of a page that has `length` characters.
    pub fn on_page(&self, page: usize, length: usize) -> Range<usize> {
        let (first, last) = (self.first(), self.last());
        if page < first.page || page > last.page {
            return 0..0;
        }
        let start = if page == first.page { first.index.min(length) } else { 0 };
        let end = if page == last.page { last.index.min(length) } else { length };
        start..end.max(start)
    }
}

/// Coordinates along and across a line of text.
fn local(line: &TextLine, p: Point) -> (f32, f32) {
    (p.x * line.dir.x + p.y * line.dir.y, p.y * line.dir.x - p.x * line.dir.y)
}

fn middle(quad: &Quad) -> Point {
    quad.bounds().center()
}

/// The character directly under a point.
pub fn char_under(text: &PageText, p: Point) -> Option<usize> {
    text.lines
        .iter()
        .filter(|l| l.bbox.expand(1.0).contains(p))
        .flat_map(|l| l.first..l.first + l.count)
        .find(|&i| text.chars[i].quad.contains(p))
}

/// The gap between characters that is closest to a point.
pub fn caret_at(text: &PageText, p: Point) -> usize {
    let distance = |l: &TextLine| {
        let dx = (l.bbox.x0 - p.x).max(p.x - l.bbox.x1).max(0.0);
        let dy = (l.bbox.y0 - p.y).max(p.y - l.bbox.y1).max(0.0);
        // Being at the same height as a line matters more than being close to it sideways.
        dx * dx + 16.0 * dy * dy
    };
    let Some(line) = text.lines.iter().filter(|l| l.count > 0).min_by(|a, b| distance(a).total_cmp(&distance(b)))
    else {
        return 0;
    };
    let x = local(line, p).0;
    let chars = line.first..line.first + line.count;
    chars.clone().find(|&i| local(line, middle(&text.chars[i].quad)).0 > x).unwrap_or(chars.end)
}

fn line_of(text: &PageText, index: usize) -> Option<&TextLine> {
    text.lines.iter().find(|l| (l.first..l.first + l.count).contains(&index))
}

/// The word around a character, for double clicks.
pub fn word_at(text: &PageText, index: usize) -> Range<usize> {
    let Some(line) = line_of(text, index) else { return index..index };
    let kind = |i: usize| {
        let c = text.chars[i].c;
        (c.is_alphanumeric() || c == '_', c.is_whitespace())
    };
    let wanted = kind(index);
    let start = (line.first..index).rev().take_while(|&i| kind(i) == wanted).last().unwrap_or(index);
    let end = (index..line.first + line.count).take_while(|&i| kind(i) == wanted).last().unwrap_or(index) + 1;
    start..end
}

/// The line around a character, for triple clicks.
pub fn line_at(text: &PageText, index: usize) -> Range<usize> {
    line_of(text, index).map_or(index..index, |l| l.first..l.first + l.count)
}

/// Shapes that cover a range of characters, one per line.
pub fn range_quads(text: &PageText, range: Range<usize>) -> Vec<Quad> {
    let mut quads = Vec::new();
    for line in &text.lines {
        let (start, end) = (line.first.max(range.start), (line.first + line.count).min(range.end));
        if start < end {
            let (a, b) = (&text.chars[start].quad, &text.chars[end - 1].quad);
            quads.push(Quad { ul: a.ul, ll: a.ll, ur: b.ur, lr: b.lr });
        }
    }
    quads
}

/// The characters of a range with line breaks.
pub fn range_text(text: &PageText, range: Range<usize>) -> String {
    let mut out = String::new();
    for line in &text.lines {
        let (start, end) = (line.first.max(range.start), (line.first + line.count).min(range.end));
        if start < end {
            if !out.is_empty() {
                out.push_str("\r\n");
            }
            out.extend(text.chars[start..end].iter().map(|c| c.c));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokodoc_engine::pdf::{Char, Rect};

    /// Characters 10 units wide, lines 12 units high with 20 units between them.
    fn page(lines: &[&str]) -> PageText {
        let mut text = PageText::default();
        for (row, line) in lines.iter().enumerate() {
            let (first, y) = (text.chars.len(), row as f32 * 20.0);
            for (i, c) in line.chars().enumerate() {
                let x = i as f32 * 10.0;
                text.chars.push(Char { c, quad: Quad::from_rect(&Rect::new(x, y, x + 10.0, y + 12.0)) });
            }
            let count = text.chars.len() - first;
            let bbox = Rect::new(0.0, y, count as f32 * 10.0, y + 12.0);
            text.lines.push(TextLine { first, count, block: 0, dir: Point::new(1.0, 0.0), bbox });
        }
        text
    }

    #[test]
    fn carets_and_words() {
        let text = page(&["Привет, мир", "две строки"]);
        assert_eq!(caret_at(&text, Point::new(2.0, 5.0)), 0);
        assert_eq!(caret_at(&text, Point::new(8.0, 5.0)), 1);
        assert_eq!(caret_at(&text, Point::new(500.0, 5.0)), 11, "to the right of the line");
        assert_eq!(caret_at(&text, Point::new(26.0, 24.0)), 11 + 3, "second line");
        assert_eq!(char_under(&text, Point::new(95.0, 5.0)), Some(9));
        assert_eq!(char_under(&text, Point::new(95.0, 15.0)), None);
        assert_eq!(word_at(&text, 2), 0..6);
        assert_eq!(word_at(&text, 9), 8..11);
        assert_eq!(line_at(&text, 13), 11..21);
    }

    #[test]
    fn ranges_become_text_and_shapes() {
        let text = page(&["Привет, мир", "две строки"]);
        assert_eq!(range_text(&text, 8..14), "мир\r\nдве");
        let quads = range_quads(&text, 8..14);
        assert_eq!(quads.len(), 2);
        assert_eq!(quads[0].bounds(), Rect::new(80.0, 0.0, 110.0, 12.0));
    }

    #[test]
    fn selection_spans_pages() {
        let caret = |page, index| Caret { page, index };
        let s = Selection { anchor: caret(3, 5), head: caret(1, 7) };
        assert_eq!(s.on_page(0, 100), 0..0);
        assert_eq!(s.on_page(1, 100), 7..100);
        assert_eq!(s.on_page(2, 100), 0..100);
        assert_eq!(s.on_page(3, 100), 0..5);
    }
}
