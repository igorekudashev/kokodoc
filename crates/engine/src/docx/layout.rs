//! Store line boundaries, not one object per glyph. Paragraph measurement is local;
//! pagination only needs the measured heights and explicit page breaks.
use super::{Align, Book, Paragraph};
use kokodoc_mupdf::{Point, Rect};
use std::{collections::HashMap, ops::Range, sync::Arc};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Paper {
    pub width: f32,
    pub height: f32,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    pub header: f32,
    pub footer: f32,
}
impl Default for Paper {
    fn default() -> Self {
        Self { width: 612., height: 792., left: 72., right: 72., top: 72., bottom: 72., header: 36., footer: 36. }
    }
}
impl Paper {
    pub fn column(self) -> f32 {
        (self.width - self.left - self.right).max(10.)
    }
}

pub(super) struct Cell {
    pub paragraphs: Range<usize>,
    pub width: f32,
    pub fill: u32,
}
pub(super) enum Block {
    Text(usize),
    Table { cells: Vec<Cell>, minimum: f32, border: u32 },
}

#[derive(Default)]
pub(super) struct Section {
    pub paper: Paper,
    pub blocks: Vec<Block>,
    pub header: Vec<Arc<Paragraph>>,
    pub footer: Vec<Arc<Paragraph>>,
}

#[derive(Clone)]
pub(super) struct Row {
    pub bytes: Range<usize>,
    pub x: f32,
    pub height: f32,
    pub baseline: f32,
    pub size: f32,
    pub extra: f32,
    pub page_after: bool,
    pub inline: Option<usize>,
}

pub(super) fn advance(c: char, width: f32, x: f32) -> f32 {
    match c {
        '\n' | '\x0c' | '\u{ad}' | '\u{200b}' => 0.,
        '\t' => 36. - x.rem_euclid(36.),
        _ => width,
    }
}

fn align(a: Align, free: f32) -> f32 {
    match a {
        Align::Center => free / 2.,
        Align::Right => free,
        _ => 0.,
    }
}

impl Paragraph {
    pub fn column(&self) -> f32 {
        self.format.frame.map_or(self.width, |f| f.width)
    }

    pub fn height(&self) -> f32 {
        self.rows.iter().map(|r| r.height).sum()
    }

    pub fn measure(&mut self) {
        let f = &self.format;
        let width = (self.column() - f.left - f.right).max(1.);
        let mut rows = Vec::new();
        let mut start = 0;
        let mut image = 0;
        // Inline figures take space in the paragraph, anchors never push the text down.
        let mut inline = self.images.iter().enumerate().filter(|(_, p)| p.inline).peekable();
        loop {
            let at = self.runs.partition_point(|r| r.bytes.end <= start);
            while let Some((i, pic)) = inline.next_if(|(_, p)| self.runs.get(at).is_none_or(|r| p.slot < Some(r.slot)))
            {
                let w = pic.matrix.a.hypot(pic.matrix.b);
                let h = pic.matrix.c.hypot(pic.matrix.d);
                rows.push(Row {
                    bytes: start..start,
                    x: f.left + align(f.align, width - w),
                    height: h + 2.,
                    baseline: h,
                    size: 0.,
                    extra: 0.,
                    page_after: false,
                    inline: Some(i),
                });
                image += 1;
            }
            if start == self.text.len() && image > 0 && !self.text.ends_with(['\n', '\x0c']) {
                break;
            }
            let indent = if start == 0 { f.first } else { 0. };
            let limit = (width - indent).max(1.);
            let mut used = 0.;
            let mut size = 0f32;
            let mut spaces = 0;
            let mut end = start;
            let mut split = None;
            let mut hard = false;
            let mut page_after = false;
            'line: for run in &self.runs[at..] {
                if inline.peek().is_some_and(|(_, p)| p.slot < Some(run.slot)) {
                    break;
                }
                let from = run.bytes.start.max(start);
                for (offset, c) in self.text[from..run.bytes.end].char_indices() {
                    let ix = from + offset;
                    if matches!(c, '\n' | '\x0c') {
                        hard = true;
                        page_after = c == '\x0c';
                        end = ix + 1;
                        break 'line;
                    }
                    let w = advance(c, run.style.font.glyph(c).1 * run.style.size, used);
                    if ix > start && used + w > limit && c != ' ' {
                        if let Some((stop, visible, largest, gaps)) = split {
                            end = stop;
                            used = visible;
                            size = largest;
                            spaces = gaps;
                        }
                        break 'line;
                    }
                    size = size.max(run.style.size);
                    end = ix + c.len_utf8();
                    used += w;
                    if c == ' ' || c == '\t' {
                        split = Some((end, used - w, size, spaces));
                        spaces += 1;
                    } else if c == '-' || c == '\u{ad}' {
                        split = Some((end, used, size, spaces));
                    }
                }
            }
            if size == 0. {
                size = self.base.size
            }
            let height =
                if f.spacing > 0. { f.spacing } else { size * 1.16 * if f.spacing < 0. { -f.spacing } else { 1. } };
            let extra = if f.align == Align::Justify && !hard && end < self.text.len() && spaces > 0 {
                (limit - used).max(0.) / spaces as f32
            } else {
                0.
            };
            rows.push(Row {
                bytes: start..end,
                x: f.left + indent + align(f.align, limit - used),
                height,
                baseline: height * 0.5 + size * 0.33,
                size,
                extra,
                page_after,
                inline: None,
            });
            if end == start || end == self.text.len() && !hard && inline.peek().is_none() {
                break;
            }
            start = end;
        }
        self.rows = rows;
    }
}

#[derive(Clone)]
pub(super) struct Piece {
    pub p: Arc<Paragraph>,
    pub rows: Range<usize>,
    pub at: Point,
}

impl Piece {
    pub fn full(p: &Arc<Paragraph>, at: Point) -> Self {
        Self { p: p.clone(), rows: 0..p.rows.len(), at }
    }
    pub fn lines(&self) -> impl Iterator<Item = (usize, &Row, Point)> {
        let mut y = self.at.y;
        self.rows.clone().map(move |i| {
            let row = &self.p.rows[i];
            let base = Point::new(self.at.x + row.x, y + row.baseline);
            y += row.height;
            (i, row, base)
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct Page {
    pub(super) paper: Paper,
    pub(super) pieces: Vec<Piece>,
    pub(super) cells: Vec<(Rect, u32, u32)>,
}
impl Page {
    pub(super) fn same(&self, other: &Self) -> bool {
        self.paper == other.paper
            && self.pieces.len() == other.pieces.len()
            && self.cells == other.cells
            && self
                .pieces
                .iter()
                .zip(&other.pieces)
                .all(|(a, b)| Arc::ptr_eq(&a.p, &b.p) && a.at == b.at && a.rows == b.rows)
    }
}

struct Flow<'a> {
    section: &'a Section,
    pages: &'a mut Vec<Page>,
    page: Page,
    y: f32,
    previous: f32,
    extras: &'a HashMap<usize, Vec<&'a Arc<Paragraph>>>,
}

impl Flow<'_> {
    fn flush(&mut self) {
        let paper = self.section.paper;
        let mut page = std::mem::replace(&mut self.page, Page { paper, ..Default::default() });
        let mut y = paper.header;
        for (i, p) in self.section.header.iter().enumerate() {
            page.pieces.insert(i, Piece::full(p, Point::new(paper.left, y)));
            y += p.height();
        }
        y = paper.height - paper.footer - self.section.footer.iter().map(|p| p.height()).sum::<f32>();
        for p in &self.section.footer {
            page.pieces.push(Piece::full(p, Point::new(paper.left, y)));
            y += p.height();
        }
        self.pages.push(page);
        self.y = paper.top;
        self.previous = 0.;
    }

    fn attach(&mut self, id: usize) {
        if let Some(extras) = self.extras.get(&id) {
            for p in extras {
                if let Some(frame) = p.format.frame {
                    self.page.pieces.push(Piece::full(p, frame.at));
                }
            }
        }
    }

    fn paragraph(&mut self, p: &Arc<Paragraph>) {
        let paper = self.section.paper;
        if p.format.page_before && !self.page.pieces.is_empty() {
            self.flush();
        }
        if let Some(frame) = p.format.frame {
            self.page.pieces.push(Piece::full(p, frame.at));
            self.attach(p.id);
            return;
        }
        let mut space = self.previous.max(p.format.before);
        let mut new = true;
        for (i, row) in p.rows.iter().enumerate() {
            if self.y > paper.top && self.y + space + row.height > paper.height - paper.bottom {
                self.flush();
                new = true;
                space = 0.;
            }
            self.y += space;
            space = 0.;
            if new {
                self.page.pieces.push(Piece { p: p.clone(), rows: i..i + 1, at: Point::new(paper.left, self.y) });
                new = false;
            } else {
                self.page.pieces.last_mut().unwrap().rows.end = i + 1;
            }
            self.y += row.height;
            if row.page_after {
                self.flush();
                new = true;
            }
        }
        self.attach(p.id);
        self.previous = p.format.after;
    }

    fn table_row(&mut self, cells: &[Cell], minimum: f32, border: u32, book: &Book) {
        let paper = self.section.paper;
        let indices = |c: &Cell| book.order.span(c.paragraphs.clone());
        let height = cells
            .iter()
            .map(|c| {
                indices(c).map(|i| book.at(i)).map(|p| p.height() + p.format.before + p.format.after).sum::<f32>() + 5.
            })
            .fold(minimum.max(5.), f32::max);
        if self.y > paper.top && self.y + self.previous + height > paper.height - paper.bottom {
            self.flush()
        }
        self.y += self.previous;
        self.previous = 0.;
        // Split an oversized table row by complete lines in each cell. A long
        // cell can continue for several pages while its neighbours are empty.
        let mut cursors: Vec<_> = cells.iter().map(|c| (indices(c).start, 0usize)).collect();
        loop {
            let available = (paper.height - paper.bottom - self.y).max(5.);
            let mut used = minimum.min(available).max(5.);
            let mut x = paper.left;
            let mut more = false;
            for (cell, (at, line)) in cells.iter().zip(&mut cursors) {
                let mut y = 2.5;
                let mut placed = false;
                let end = indices(cell).end;
                while *at < end {
                    let p = book.at(*at);
                    let first = *line;
                    let top = if first == 0 { y + p.format.before } else { y };
                    let mut bottom = top;
                    for row in &p.rows[first..] {
                        if bottom + row.height + 2.5 > available + 0.001 && (placed || *line > first) {
                            break;
                        }
                        bottom += row.height;
                        *line += 1;
                    }
                    if first == *line {
                        break;
                    }
                    let pos = p.format.frame.map_or(Point::new(x + 5., self.y + top), |f| f.at);
                    self.page.pieces.push(Piece { p: p.clone(), rows: first..*line, at: pos });
                    y = bottom;
                    placed = true;
                    if *line < p.rows.len() {
                        break;
                    }
                    self.attach(p.id);
                    y += p.format.after;
                    *line = 0;
                    *at += 1;
                }
                used = used.max(y + 2.5);
                more |= *at < end;
                x += cell.width;
            }
            x = paper.left;
            for cell in cells {
                self.page.cells.push((Rect::new(x, self.y, x + cell.width, self.y + used), cell.fill, border));
                x += cell.width;
            }
            self.y += used;
            if !more {
                break;
            }
            self.flush();
        }
    }
}

impl Book {
    pub(super) fn paginate(&self) -> Vec<Page> {
        let mut pages = Vec::new();
        let mut extras: HashMap<usize, Vec<_>> = HashMap::new();
        for p in &self.current[self.original.len()..] {
            if let Some(id) = p.anchor {
                // Floating additions are written just after the source XML
                // paragraph, even when it has since been split or joined.
                let owner = self.current[id].owner;
                let end = self.order.span(0..owner + 1).end;
                if let Some(&last) = self.order.ids[..end].last() {
                    extras.entry(last).or_default().push(p);
                }
            }
        }
        for section in &self.sections {
            let paper = section.paper;
            let mut flow = Flow {
                section,
                pages: &mut pages,
                page: Page { paper, ..Default::default() },
                y: paper.top,
                previous: 0.,
                extras: &extras,
            };
            for b in &section.blocks {
                match b {
                    Block::Text(id) => {
                        for i in self.order.span(*id..*id + 1) {
                            flow.paragraph(self.at(i));
                        }
                    }
                    Block::Table { cells, minimum, border } => flow.table_row(cells, *minimum, *border, self),
                }
            }
            flow.flush();
        }
        pages
    }
}
