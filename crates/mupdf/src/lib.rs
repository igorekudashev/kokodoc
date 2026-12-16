//! Safe wrapper around the parts of MuPDF used by kokodoc.
//!
//! Threading model (see AGENTS.md, section about threads):
//! * every thread uses its own `fz_context`, cloned on first use from one global context, so fonts,
//!   decoded images and glyphs are shared through MuPDF's store;
//! * a [`Document`] may move between threads but is used by one thread at a time (`Send`, not `Sync`);
//! * a [`DisplayList`] is immutable and may be rasterised by many threads at once.

mod basefonts;
mod document;
mod drawing;
pub mod ffi;
mod font;
mod geometry;
mod object;
pub mod sysfont;

use std::ffi::{CStr, CString};
use std::fmt;
use std::sync::{Mutex, OnceLock};

pub use document::{
    Changes, Char, Cookie, DisplayList, DocInfo, Document, Encryption, ImageInfo, LIST_ANNOTS, LIST_WIDGETS, Link,
    ListStats, Operation, OutlineItem, PageInfo, PageText, SaveOptions, SaveProgress, TextLine, encode_jpeg,
};
pub use drawing::{Drawing, PositionedGlyph};
pub use font::{Font, FontFile, FontFileInfo, FontInfo, Glyph};
pub use geometry::{Matrix, Point, Quad, Rect};
pub use object::{Kind, Obj};

/// Allocator of the whole program, including MuPDF: many threads draw at once, and Windows' own heap makes
/// them wait for each other.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: i32,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self { code: -1, message: message.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Turns a shim return code into a `Result`, fetching the message of this thread.
pub(crate) fn check(code: i32) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    let message = unsafe { CStr::from_ptr(ffi::kk_last_error()) }.to_string_lossy().into_owned();
    Err(Error { code, message })
}

struct RawContext(*mut ffi::fz_context);
unsafe impl Send for RawContext {}

static BASE: OnceLock<Mutex<RawContext>> = OnceLock::new();
static STORE_LIMIT: OnceLock<usize> = OnceLock::new();
const DEFAULT_STORE: usize = 512 << 20;

/// Sets the size limit of MuPDF's cache of decoded images and fonts. Must come before any other call.
pub fn set_store_limit(bytes: usize) {
    let _ = STORE_LIMIT.set(bytes);
}

struct ThreadContext(*mut ffi::fz_context);

impl Drop for ThreadContext {
    fn drop(&mut self) {
        unsafe { ffi::kk_drop_context(self.0) }
    }
}

thread_local! {
    static CONTEXT: ThreadContext = {
        let base = BASE.get_or_init(|| {
            let raw = unsafe { ffi::kk_new_context(*STORE_LIMIT.get_or_init(|| DEFAULT_STORE)) };
            assert!(!raw.is_null(), "cannot create a MuPDF context");
            Mutex::new(RawContext(raw))
        });
        let guard = base.lock().unwrap();
        let raw = unsafe { ffi::kk_clone_context(guard.0) };
        assert!(!raw.is_null(), "cannot clone a MuPDF context");
        ThreadContext(raw)
    };
}

/// Context of the current thread.
pub(crate) fn ctx() -> *mut ffi::fz_context {
    CONTEXT.with(|c| c.0)
}

/// Frees cached resources until at most `percent` of the cache limit is used.
pub fn shrink_store(percent: u32) {
    unsafe { ffi::kk_shrink_store(ctx(), percent) }
}

/// Minimum line width in pixels for rendering on the current thread.
pub fn set_min_line_width(width: f32) {
    unsafe { ffi::kk_set_min_line_width(ctx(), width) }
}

pub(crate) fn cstring(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error::new("string contains a zero byte"))
}

/// Takes ownership of a block allocated by the shim.
pub(crate) fn take_bytes(b: ffi::kk_bytes) -> Vec<u8> {
    take_array(b.data, b.len)
}

/// Copies an array allocated by the shim and frees it.
pub(crate) fn take_array<T: Copy>(ptr: *mut T, len: usize) -> Vec<T> {
    if ptr.is_null() {
        return Vec::new();
    }
    unsafe {
        let v = std::slice::from_raw_parts(ptr, len).to_vec();
        ffi::kk_free(ptr.cast());
        v
    }
}
