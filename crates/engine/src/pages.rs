//! The list of pages as the user interface sees it.
//!
//! A page has two identities. Its [`PageId`] never changes: selections, links and commands use it. Its
//! [`PageKey`] stands for its *appearance*: editing a page gives it a new key, undo brings the old key back.
//! Rendered pictures are cached by key, so after an undo or a move they are shown at once, without drawing
//! the page again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use kokodoc_mupdf::{Matrix, PageInfo, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(pub u64);

fn next_number() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl PageKey {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(next_number())
    }
}

/// A file that pages can be read from without the main document. Saving gives the document's own file a new
/// number, because the pages in it are counted differently afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId(u64);

impl FileId {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self(next_number())
    }
}

/// A page inside a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageSource {
    pub file: FileId,
    pub index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageEntry {
    pub id: PageId,
    pub key: PageKey,
    /// Where the same page can be read by other threads. `None` when the page has unsaved changes and only
    /// the main document knows what it looks like.
    pub source: Option<PageSource>,
    /// Visible size in points, rotation applied.
    pub width: f32,
    pub height: f32,
    pub rotate: i32,
    /// PDF user space -> view space.
    pub to_view: Matrix,
    /// The size has been read from the file; until then it is a guess.
    pub measured: bool,
    pub layers: Option<Layers>,
}

/// A page that takes long to draw, while something on it is being changed. It consists of two pictures: the page
/// without the changed thing, and the thing alone. Only the second one changes, and it can be moved without
/// drawing anything. All areas are in view space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layers {
    /// The page without the thing. It looks like `original` everywhere except in `hole`.
    pub below: PageKey,
    pub original: PageKey,
    pub hole: Rect,
    /// The thing alone, with nothing around it, and where it is.
    pub above: PageKey,
    pub area: Rect,
    pub thing: Thing,
    /// Its position: the movement of a text from its original place, or the matrix of a picture.
    pub place: Matrix,
}

/// Something on a page, counted as in [`crate::session::Session::page_objects`] for the original page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thing {
    Diagram(u32),
    DiagramLabel(u32),
    NewText,
    Text(usize),
    SelectedLines,
    Picture(usize),
}

impl PageEntry {
    /// A page that was not in the document before.
    pub fn new(info: &PageInfo) -> Self {
        Self {
            id: PageId(next_number()),
            key: PageKey::new(),
            source: None,
            width: info.width,
            height: info.height,
            rotate: info.rotate,
            to_view: info.to_view,
            measured: true,
            layers: None,
        }
    }

    /// The page looks different from now on.
    pub fn change(&mut self, info: &PageInfo) {
        *self = Self { id: self.id, ..Self::new(info) };
    }

    pub fn set_info(&mut self, info: &PageInfo) {
        self.width = info.width;
        self.height = info.height;
        self.rotate = info.rotate;
        self.to_view = info.to_view;
        self.measured = true;
    }
}

#[derive(Clone, Debug, Default)]
pub struct PageTable {
    pub entries: Vec<PageEntry>,
}

impl PageTable {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn index_of(&self, key: PageKey) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }
    pub fn index_of_id(&self, id: PageId) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }
    /// Positions of many pages at once.
    pub fn positions(&self) -> HashMap<PageId, usize> {
        self.entries.iter().enumerate().map(|(i, e)| (e.id, i)).collect()
    }
}
