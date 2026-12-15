//! The list of pages as the user interface sees it.
//!
//! Every page has a key that identifies its *appearance*: editing a page gives it a new key, undo brings
//! the old key back. Rendered pictures are cached by key, so after an undo or a move they are shown at
//! once, without drawing the page again.

use std::sync::atomic::{AtomicU64, Ordering};

use koko_mupdf::{Matrix, PageInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageKey(pub u64);

impl PageKey {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Default for PageKey {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageEntry {
    pub key: PageKey,
    /// Index of the same page in the file on disk. `None` when the page has unsaved changes and only the
    /// main document knows what it looks like.
    pub source: Option<u32>,
    /// Visible size in points, rotation applied.
    pub width: f32,
    pub height: f32,
    pub rotate: i32,
    /// PDF user space -> view space.
    pub to_view: Matrix,
    /// The size has been read from the file; until then it is a guess.
    pub measured: bool,
}

impl PageEntry {
    pub fn guess(source: u32, like: &PageInfo) -> Self {
        Self { measured: false, source: Some(source), ..Self::unsaved(like) }
    }

    /// Entry of a page that differs from the file.
    pub fn unsaved(info: &PageInfo) -> Self {
        Self {
            key: PageKey::new(),
            source: None,
            width: info.width,
            height: info.height,
            rotate: info.rotate,
            to_view: info.to_view,
            measured: true,
        }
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
}
