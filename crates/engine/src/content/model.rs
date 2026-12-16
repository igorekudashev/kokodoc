//! Plain data describing what is on a page: shown strings, glyphs, images, fonts, colours.
//!
//! The model owns everything it needs and has no references into MuPDF, so it can be kept between
//! commands and compared in tests. Coordinates are in page space: PDF units, y grows upwards.

use std::ops::Range;
use std::sync::Arc;

use kokodoc_mupdf::{FontInfo, Glyph, Matrix, Point, Quad, Rect};

/// A content stream: the page itself or a form XObject drawn by it.
#[derive(Clone, Debug)]
pub struct Scope {
    pub data: Arc<Vec<u8>>,
    pub kind: ScopeKind,
}

/// State after the last operation of a scope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScopeEnd {
    pub ctm: Matrix,
    pub clip: Rect,
    /// Number of `q` without `Q`.
    pub open: usize,
}

#[derive(Clone, Debug)]
pub enum ScopeKind {
    /// The page's streams joined together; each part remembers its object.
    Page { parts: Vec<StreamPart> },
    /// A form XObject: where it is drawn from and under which name.
    Form { object: i32, name: String, parent: usize, call: Range<usize> },
}

#[derive(Clone, Debug)]
pub struct StreamPart {
    pub object: i32,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShowItem {
    Text(Vec<u8>),
    /// Adjustment in thousandths of the font size, as in `TJ`.
    Offset(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowKind {
    /// `Tj` or `TJ`
    Plain,
    /// `'`
    NextLine,
    /// `"`
    NextLineSpaced,
}

/// A colour exactly as the page sets it, plus its approximate appearance for the user interface.
#[derive(Clone, Debug, PartialEq)]
pub struct Color {
    /// Operators that select the colour, for example `0 0 1 rg`.
    pub code: Arc<[u8]>,
    pub rgb: [u8; 3],
}

/// Text attributes shared by neighbouring show operations.
#[derive(Clone, Debug, PartialEq)]
pub struct TextState {
    /// Index into [`PageModel::fonts`].
    pub font: Option<usize>,
    /// Name of the font in the resources of the current scope.
    pub font_name: Arc<str>,
    pub size: f32,
    pub char_space: f32,
    pub word_space: f32,
    /// 1.0 is normal.
    pub horizontal_scale: f32,
    pub rise: f32,
    /// 3 is invisible text: the recognised layer of scanned pages.
    pub render_mode: i32,
    pub fill: Color,
    pub stroke: Color,
    pub ctm: Matrix,
    /// Bounds of the clipping area in page space.
    pub clip: Rect,
}

/// A `q … Q` pair that contains text or images.
#[derive(Clone, Debug)]
pub struct Block {
    pub parent: Option<usize>,
    /// From right after `q` to right after the matching `Q`.
    pub range: Range<usize>,
    /// Transform and clipping at the start, which are in force again after the end.
    pub ctm: Matrix,
    pub clip: Rect,
    /// Number of things drawn inside.
    pub paints: usize,
}

#[derive(Clone, Debug)]
pub struct Show {
    pub scope: usize,
    /// Innermost enclosing block.
    pub block: Option<usize>,
    /// Bytes of the operation including its operands.
    pub range: Range<usize>,
    pub kind: ShowKind,
    pub items: Vec<ShowItem>,
    pub state: Arc<TextState>,
    /// Line matrix and text matrix at the moment the first glyph is placed.
    pub line_matrix: Matrix,
    pub text_matrix: Matrix,
    /// Total movement along the text x axis, in text space.
    pub advance: f32,
    /// The next show operation continues where this one ends.
    pub end_is_used: bool,
    /// Index of the first glyph and number of glyphs in [`PageModel::glyphs`].
    pub glyphs: Range<usize>,
}

#[derive(Clone, Debug)]
pub struct PlacedGlyph {
    pub show: usize,
    /// Position inside the show operation: item number and byte offset in its string.
    pub item: usize,
    pub byte: usize,
    pub glyph: Glyph,
    /// Offset from the start of the show operation along the text x axis, in text space.
    pub x: f32,
    /// Advance including character and word spacing, in text space.
    pub advance: f32,
    pub origin: Point,
    /// Cell between ascender and descender.
    pub quad: Quad,
}

#[derive(Clone, Debug)]
pub struct FontEntry {
    /// Object number, or `None` for a font written directly into the resources.
    pub object: Option<i32>,
    /// A place where the font can be found again: scope and resource name.
    pub found: (usize, String),
    /// /BaseFont from the PDF, with the subset tag.
    pub base_font: String,
    pub info: FontInfo,
}

#[derive(Clone, Debug)]
pub struct PlacedImage {
    /// The matching face and outline of a tagged diagram shadow, if any.
    pub(super) backdrop: Option<Box<super::backdrop::Backdrop>>,
    pub scope: usize,
    pub range: Range<usize>,
    /// Resource name; `None` for an inline image.
    pub name: Option<String>,
    pub object: Option<i32>,
    /// Maps the unit square to page space.
    pub matrix: Matrix,
    pub clip: Rect,
    /// Innermost enclosing block. If it draws nothing else, moving the whole block keeps the image and
    /// its clipping together.
    pub block: Option<usize>,
}

/// Everything the editor knows about the contents of a page.
#[derive(Clone, Debug, Default)]
pub struct PageModel {
    /// Object number of the page.
    pub object: i32,
    pub scopes: Vec<Scope>,
    pub fonts: Vec<FontEntry>,
    pub shows: Vec<Show>,
    pub glyphs: Vec<PlacedGlyph>,
    pub images: Vec<PlacedImage>,
    pub blocks: Vec<Block>,
    /// Transform and clipping at the start of every scope, and what its operations leave behind.
    pub scope_starts: Vec<(Matrix, Rect)>,
    pub scope_ends: Vec<ScopeEnd>,
    /// Horizontal and vertical edges of drawn lines and boxes: borders of tables, for example.
    pub rules: Vec<Rect>,
    /// The page was too complex and the model covers only a part of it.
    pub truncated: bool,
}

impl PageModel {
    pub fn show_of(&self, glyph: usize) -> &Show {
        &self.shows[self.glyphs[glyph].show]
    }

    /// Position in the drawing order of the page: larger numbers are drawn later, above the others.
    pub fn order(&self, mut scope: usize, mut offset: usize) -> usize {
        while let ScopeKind::Form { parent, call, .. } = &self.scopes[scope].kind {
            (scope, offset) = (*parent, call.start);
        }
        offset
    }

    pub fn font_of(&self, state: &TextState) -> Option<&FontEntry> {
        state.font.map(|f| &self.fonts[f])
    }
}

impl Show {
    /// Font size 1 glyph space -> page space for a glyph at `x`.
    pub fn glyph_matrix(&self, x: f32) -> Matrix {
        let s = &self.state;
        Matrix::new(s.size * s.horizontal_scale, 0.0, 0.0, s.size, x, s.rise).then(&self.text_matrix).then(&s.ctm)
    }
}
