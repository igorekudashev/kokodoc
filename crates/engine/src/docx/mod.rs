//! Native WordprocessingML. Only the document worker owns the editable model and XML.
//! Published pages share the measured paragraphs. No glyph quads or decoded pictures
//! are retained per page just to paginate or search a book.
mod actor;
mod cursor;
mod edit;
mod flow;
mod layout;
mod package;
mod page;
mod read;
mod styles;
mod write;

pub(crate) use actor::{Word, run};
pub use cursor::{CaretView, Input, Movement, Pick, Styling};

use crate::{content::Align, objects::Look};
use kokodoc_mupdf::{Error, FontFile, Matrix, Point};
use std::{ops::Range, path::Path, sync::Arc};

pub fn is_docx(path: &Path) -> bool {
    path.extension().is_some_and(|s| s.eq_ignore_ascii_case("docx"))
}

fn invalid() -> Error {
    Error::new("invalid Word document")
}
fn bad_edit() -> Error {
    Error::new("invalid Word edit")
}

const EMU: f32 = 12700.;
const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

struct Font {
    file: FontFile,
    id: usize,
    // ASCII and Cyrillic are accessed without a lock or a call to FreeType.
    common: Box<[(u32, f32)]>,
}

impl Font {
    fn glyph(&self, c: char) -> (u32, f32) {
        let c = if c.is_whitespace() { ' ' } else { c };
        self.common.get(c as usize).copied().unwrap_or_else(|| self.file.glyph(c).unwrap_or((0, 0.55)))
    }
}

#[derive(Clone)]
struct Style {
    font: Arc<Font>,
    size: f32,
    color: [u8; 3],
    underline: bool,
    strike: bool,
    highlight: u32,
}

impl PartialEq for Style {
    fn eq(&self, other: &Self) -> bool {
        self.font.id == other.font.id
            && self.size == other.size
            && self.color == other.color
            && self.underline == other.underline
            && self.strike == other.strike
            && self.highlight == other.highlight
    }
}

impl Style {
    fn look(&self) -> Look {
        let f = &kokodoc_mupdf::sysfont::system_fonts().faces()[self.font.id];
        Look {
            family: f.family.clone(),
            face: Some(self.font.id),
            bold: f.bold,
            italic: f.italic,
            size: self.size,
            color: self.color,
        }
    }
}

#[derive(Clone)]
struct Run {
    bytes: Range<usize>,
    // Byte position of the original text/tab/break element in the XML.
    slot: usize,
    style: Style,
    link: Option<Arc<str>>,
}

#[derive(Clone, Copy, PartialEq)]
struct Frame {
    at: Point,
    width: f32,
}

#[derive(Clone, Default, PartialEq)]
struct Format {
    align: Align,
    left: f32,
    right: f32,
    first: f32,
    before: f32,
    after: f32,
    // Positive for exact line height, negative for a multiplier.
    spacing: f32,
    page_before: bool,
    heading: Option<usize>,
    frame: Option<Frame>,
    list: Option<(u32, usize)>,
}

#[derive(Clone)]
struct Image {
    slot: Option<usize>,
    // A new picture in a paragraph spanning pages needs a position within the text.
    insert_at: Option<usize>,
    id: u32,
    media: package::Media,
    // Inline images are positioned on their line during measurement.
    inline: bool,
    behind: bool,
    matrix: Matrix,
}

struct Following {
    name: String,
    format: Format,
    base: Style,
}

#[derive(Clone)]
struct Paragraph {
    id: usize,
    // The original XML paragraph that owns this slot, including after a split.
    owner: usize,
    // Consecutive siblings within a section or a table cell may be joined.
    chain: usize,
    next: Option<Arc<Following>>,
    following: bool,
    // New paragraphs have no source range. Only floating additions have an anchor.
    source: Option<Range<usize>>,
    anchor: Option<usize>,
    scope: usize,
    format: Format,
    base: Style,
    label: String,
    text: String,
    runs: Vec<Run>,
    images: Vec<Image>,
    width: f32,
    rows: Vec<layout::Row>,
}

impl Paragraph {
    fn push(&mut self, text: &str, slot: usize, style: Style, link: Option<Arc<str>>) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        if let Some(last) = self.runs.last_mut()
            && last.slot == slot
            && last.style == style
            && last.link == link
        {
            last.bytes.end = self.text.len();
        } else {
            self.runs.push(Run { bytes: start..self.text.len(), slot, style, link });
        }
    }
}

struct Book {
    order: Arc<flow::Order>,
    lists: styles::Lists,
    original: Vec<Arc<Paragraph>>,
    current: Vec<Arc<Paragraph>>,
    bookmarks: std::collections::HashMap<usize, Vec<String>>,
    sections: Vec<layout::Section>,
    next_image: u32,
    fonts: styles::Fonts,
}
