//! What can be edited on a page, described in the coordinates of the user interface: points from the upper
//! left corner of the page, y down.

mod manual;
pub(crate) use manual::SourceLine;
pub use manual::{JoinError, LineId};

use std::ops::Range;

use kokodoc_mupdf::sysfont::system_fonts;
use kokodoc_mupdf::{Document, Matrix, Point, Quad, Result};

use crate::content::fonts::face_id;
use crate::content::{
    Align, CharStyle, FaceId, Frame, LaidLine, NewChar, PageModel, TextBlock, find_blocks, find_lines, read_page,
};
use crate::pages::{PageId, PageKey};

/// Whether paragraphs or single lines are edited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Grouping {
    #[default]
    Paragraphs,
    Lines,
}

#[derive(Clone, Debug, Default)]
pub struct PageObjects {
    pub pictures: Vec<Picture>,
    pub texts: Vec<Text>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    /// Maps the unit square (y up) to the page.
    pub matrix: Matrix,
    /// Visible part of the picture.
    pub visible: kokodoc_mupdf::Rect,
    /// Larger numbers are drawn later and cover what is below them.
    pub order: usize,
}

impl Picture {
    pub fn quad(&self) -> Quad {
        unit_quad(&self.matrix)
    }
}

/// Corners of the unit square, whose upper edge is at y = 1.
pub fn unit_quad(m: &Matrix) -> Quad {
    let corner = |x: f32, y: f32| m.apply(Point::new(x, y));
    Quad { ul: corner(0.0, 1.0), ur: corner(1.0, 1.0), ll: corner(0.0, 0.0), lr: corner(1.0, 0.0) }
}

/// How characters look.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// Name of the font as a person would write it.
    pub family: String,
    /// The same or a similar installed font.
    pub face: Option<FaceId>,
    pub bold: bool,
    pub italic: bool,
    pub size: f32,
    pub color: [u8; 3],
}

/// A line of text with the positions of its characters.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLine {
    pub chars: Range<usize>,
    /// Start of the baseline, and the unit vector along it.
    pub origin: Point,
    pub dir: Point,
    /// Left edge of every character and the end of the last one, along the baseline.
    pub edges: Vec<f32>,
    /// Extent above and below the baseline; `descent` is negative.
    pub ascent: f32,
    pub descent: f32,
}

impl TextLine {
    fn new(line: &LaidLine, dir: Point, to_view: &Matrix) -> Self {
        let along = to_view.apply_vector(dir);
        // Very large pages use units of more than a point.
        let scale = along.x.hypot(along.y);
        Self {
            chars: line.chars.clone(),
            origin: to_view.apply(line.origin),
            dir: Point::new(along.x / scale, along.y / scale),
            edges: line.edges.iter().map(|e| e * scale).collect(),
            ascent: line.ascent * scale,
            descent: line.descent * scale,
        }
    }

    /// Point at `x` along the baseline and `y` above it.
    pub fn at(&self, x: f32, y: f32) -> Point {
        // On the page y points up, on the screen down: "above" is to the left of the direction.
        Point::new(self.origin.x + self.dir.x * x + self.dir.y * y, self.origin.y + self.dir.y * x - self.dir.x * y)
    }

    /// Inverse of [`TextLine::at`].
    pub fn to_local(&self, p: Point) -> Point {
        let (dx, dy) = (p.x - self.origin.x, p.y - self.origin.y);
        Point::new(dx * self.dir.x + dy * self.dir.y, dx * self.dir.y - dy * self.dir.x)
    }

    pub fn quad(&self, x0: f32, x1: f32) -> Quad {
        Quad {
            ul: self.at(x0, self.ascent),
            ur: self.at(x1, self.ascent),
            ll: self.at(x0, self.descent),
            lr: self.at(x1, self.descent),
        }
    }
}

/// Text that is edited as a whole.
#[derive(Clone, Debug)]
pub struct Text {
    pub quad: Quad,
    pub chars: Vec<char>,
    /// Number of the look of every character.
    pub looks_of: Vec<usize>,
    pub looks: Vec<Look>,
    pub lines: Vec<TextLine>,
    pub shape: Shape,
    /// The immutable original rows, independent of automatic paragraph grouping.
    pub(crate) source: Vec<SourceLine>,
    /// See [`Picture::order`].
    pub order: usize,
}

/// Arrangement of a text, which can be changed like its characters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// Movement from its original place.
    pub offset: Point,
    pub align: Align,
    /// Edges of the column along the baseline, from the start of the first line.
    pub left: f32,
    pub right: f32,
    /// Words move to the next line when they reach the right edge.
    pub wraps: bool,
    /// Distance between baselines.
    pub pitch: f32,
}

impl PageObjects {
    pub(crate) fn read(doc: &Document, index: usize, grouping: Grouping) -> Result<Self> {
        let to_view = doc.page_info(index)?.to_view;
        let page = read_page(doc, index)?;
        let pictures = page.images.iter().map(|image| {
            let matrix = image.matrix.then(&to_view);
            let visible = unit_quad(&matrix).bounds().intersect(&to_view.apply_rect(&image.clip));
            Picture { matrix, visible, order: page.order(image.scope, image.range.start) }
        });
        let texts = blocks(&page, grouping);
        Ok(Self {
            pictures: pictures.collect(),
            texts: texts.iter().map(|block| Text::new(&page, block, &to_view)).collect(),
        })
    }
}

pub(crate) fn blocks(page: &PageModel, grouping: Grouping) -> Vec<TextBlock> {
    let lines = find_lines(page);
    match grouping {
        Grouping::Paragraphs => find_blocks(page, &lines),
        Grouping::Lines => lines.into_iter().filter(|l| !l.hidden).map(TextBlock::from_line).collect(),
    }
}

impl Text {
    fn new(page: &PageModel, block: &TextBlock, to_view: &Matrix) -> Self {
        let mut looks: Vec<(usize, Look)> = Vec::new();
        let mut looks_of = Vec::with_capacity(block.chars.len());
        for i in 0..block.chars.len() {
            let show = page.glyphs[block.glyph_near(i)].show;
            let known = looks.iter().position(|(s, _)| *s == show);
            let number = known.unwrap_or_else(|| {
                let look = look_of(page, show);
                // Many operations share the same look.
                let same = looks.iter().position(|(_, l)| *l == look);
                same.unwrap_or_else(|| {
                    looks.push((show, look));
                    looks.len() - 1
                })
            });
            looks_of.push(number);
        }
        let shows = block.lines.iter().flat_map(|l| &l.glyphs).map(|g| page.show_of(g.glyph));
        let order = shows.map(|s| page.order(s.scope, s.range.start)).max().unwrap_or(0);
        let ends = block.starts.iter().skip(1).copied().chain([block.chars.len()]);
        let lines = block.lines.iter().zip(block.starts.iter().copied().zip(ends)).map(|(line, (start, end))| {
            let mut edges: Vec<f32> = line.chars.iter().map(|c| c.x0).collect();
            edges.resize(end - start + 1, line.chars.last().map_or(0.0, |c| c.x1));
            let (ascent, descent) = (line.ascent, line.descent);
            let laid = LaidLine { chars: start..end, origin: line.origin, edges, ascent, descent };
            TextLine::new(&laid, block.dir, to_view)
        });
        Self {
            quad: block.quad().transform(to_view),
            source: block.lines.iter().map(SourceLine::of).collect(),
            chars: block.chars.iter().map(|c| c.c).collect(),
            looks_of,
            looks: looks.into_iter().map(|(_, look)| look).collect(),
            lines: lines.collect(),
            order,
            shape: Shape {
                offset: Point::new(0.0, 0.0),
                align: block.align,
                left: block.left,
                right: block.right,
                wraps: block.wraps,
                pitch: block.pitch,
            },
        }
    }
}

fn look_of(page: &PageModel, show: usize) -> Look {
    let show = &page.shows[show];
    let m = show.glyph_matrix(0.0);
    let along = m.apply_vector(Point::new(1.0, 0.0));
    let size = m.det().abs() / along.x.hypot(along.y);
    // Files are full of sizes like 10.98.
    let size = if (size - size.round()).abs() < 0.06 { size.round() } else { (size * 10.0).round() / 10.0 };
    let color = show.state.fill.rgb;
    let Some(font) = page.font_of(&show.state) else {
        return Look { family: String::new(), face: None, bold: false, italic: false, size, color };
    };
    let (bold, italic) = (font.info.bold, font.info.italic);
    let face =
        system_fonts().find(&font.base_font, bold, italic).or(system_fonts().find(&font.info.name, bold, italic));
    let name = kokodoc_mupdf::sysfont::strip_subset_tag(&font.base_font);
    let name = name.split([',', '-']).next().unwrap_or(name).to_owned();
    let family = face.map_or(name, |f| f.family.clone());
    let (bold, italic) = face.map_or((bold, italic), |f| (f.bold, f.italic));
    Look { family, face: face.map(face_id), bold, italic, size, color }
}

/// What the user interface wants a text to become.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub page: PageId,
    pub target: TextTarget,
    pub chars: Vec<EditChar>,
    pub shape: Shape,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TextTarget {
    /// New text whose first baseline begins here.
    New { at: Point },
    /// Text number `index` of the page as it looked under this key.
    Existing { key: PageKey, grouping: Grouping, index: usize },
    /// Selected rows in reading order, identified by their first glyph on this version of the page.
    Lines { key: PageKey, glyphs: Vec<usize> },
}

#[derive(Clone, Debug, PartialEq)]
pub struct EditChar {
    pub c: char,
    /// Position in the original text if the character was there before.
    pub keep: Option<usize>,
    /// Position in the original text of the character whose look is imitated.
    pub like: Option<usize>,
    /// Changed attributes; for new text all of them are given.
    pub face: Option<FaceId>,
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
}

/// State of what is being changed, as it is shown on the page right now.
#[derive(Clone, Debug, Default)]
pub struct Draft {
    /// Number of the request this answers.
    pub number: u64,
    /// Positions of the characters, if it is a text, and how far it is from its original place.
    pub lines: Vec<TextLine>,
    pub offset: Point,
    /// Characters that no installed font can show.
    pub missing: Vec<char>,
    /// Fonts used in place of the original one.
    pub substitutes: Vec<String>,
    pub problem: Option<String>,
}

impl TextEdit {
    pub(crate) fn chars_for(&self, block: &TextBlock) -> Vec<NewChar> {
        let like = |i: usize| block.glyph_near(i.min(block.chars.len().saturating_sub(1)));
        let chars = self.chars.iter().map(|e| NewChar {
            c: e.c,
            keep: e.keep.filter(|&k| block.chars.get(k).is_some_and(|b| b.c == e.c)),
            style: CharStyle { like: e.like.map(like), face: e.face, size: e.size, color: e.color },
        });
        chars.collect()
    }

    /// Shape of the block in page space. `from_view`: view space -> page space.
    pub(crate) fn frame_for(&self, block: &TextBlock, from_view: &Matrix) -> Frame {
        let shape = &self.shape;
        // A changed column starts all its lines at the same edge.
        let same_left = (shape.left - block.left).abs() < 1e-3 && shape.align == block.align;
        Frame {
            offset: from_view.apply_vector(shape.offset),
            left: shape.left,
            right: shape.right,
            indent: if same_left { block.indent } else { 0.0 },
            pitch: shape.pitch,
            align: shape.align,
            wraps: shape.wraps,
        }
    }
}

impl Draft {
    pub(crate) fn lines(lines: &[LaidLine], dir: Point, to_view: &Matrix) -> Vec<TextLine> {
        lines.iter().map(|line| TextLine::new(line, dir, to_view)).collect()
    }
}
