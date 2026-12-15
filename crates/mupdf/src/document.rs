//! Documents, pages, display lists, text extraction and saving.

use std::cell::UnsafeCell;
use std::ffi::CStr;
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};

use crate::ffi;
use crate::geometry::{Matrix, Point, Quad, Rect};
use crate::object::Obj;
use crate::{Error, Result, check, cstring, ctx, take_array, take_bytes};

/// Draw annotations into the display list.
pub const LIST_ANNOTS: i32 = 1;
/// Draw form fields into the display list.
pub const LIST_WIDGETS: i32 = 2;

pub struct Document {
    raw: NonNull<ffi::pdf_document>,
    /// Which versions of changed objects earlier saves have written to the file.
    disk: NonNull<ffi::kk_disk_state>,
    /// `Send` but not `Sync`: MuPDF allows only one thread at a time inside a document.
    _not_sync: PhantomData<UnsafeCell<()>>,
}

unsafe impl Send for Document {}

impl Drop for Document {
    fn drop(&mut self) {
        unsafe {
            ffi::kk_drop_disk_state(ctx(), self.disk.as_ptr());
            ffi::kk_drop_document(ctx(), self.raw.as_ptr());
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DocInfo {
    /// 17 means PDF 1.7.
    pub version: i32,
    /// The file was damaged and its object table had to be rebuilt.
    pub was_repaired: bool,
    pub can_save_incrementally: bool,
    pub is_encrypted: bool,
    pub object_count: usize,
    pub file_size: i64,
}

pub type PageInfo = ffi::kk_page_info;
pub type ListStats = ffi::kk_list_stats;

/// Progress of a running save, shared between threads.
pub type SaveProgress = ffi::kk_save_progress;

impl SaveProgress {
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Relaxed).max(0) as u64
    }
    /// Makes the save stop with an error; an existing file keeps its old contents.
    pub fn cancel(&self) {
        self.cancel.store(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Encryption {
    Keep,
    Remove,
    Aes256 { user_password: String, owner_password: String },
}

#[derive(Clone, Debug)]
pub struct SaveOptions {
    /// 0 keeps everything, 1 drops unused objects, 2 also renumbers, 3 also merges duplicates.
    pub garbage: i32,
    pub compress: bool,
    pub use_object_streams: bool,
    pub encryption: Encryption,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Char {
    pub c: char,
    pub quad: Quad,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextLine {
    pub first: usize,
    pub count: usize,
    /// Lines with the same value belong to one paragraph-like block.
    pub block: u32,
    pub dir: Point,
    pub bbox: Rect,
}

/// Text of one page in reading order, coordinates in view space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageText {
    pub chars: Vec<Char>,
    pub lines: Vec<TextLine>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutlineItem {
    pub title: String,
    pub depth: usize,
    pub page: Option<usize>,
    pub y: f32,
    pub is_open: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub rect: Rect,
    /// Target inside the document: page and distance from its top.
    pub page: Option<(usize, f32)>,
    pub uri: String,
}

/// Cancels a running operation from another thread.
pub struct Cookie(UnsafeCell<ffi::fz_cookie>);

unsafe impl Send for Cookie {}
unsafe impl Sync for Cookie {}

impl Default for Cookie {
    fn default() -> Self {
        Self(UnsafeCell::new(ffi::fz_cookie { abort: 0, progress: 0, progress_max: 0, errors: 0, incomplete: 0 }))
    }
}

impl Cookie {
    fn abort_flag(&self) -> &AtomicI32 {
        unsafe { AtomicI32::from_ptr(&raw mut (*self.0.get()).abort) }
    }
    pub fn cancel(&self) {
        self.abort_flag().store(1, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.abort_flag().load(Ordering::Relaxed) != 0
    }
}

fn cookie_ptr(cookie: Option<&Cookie>) -> *mut ffi::fz_cookie {
    cookie.map_or(null_mut(), |c| c.0.get())
}

/// Zero-terminated UTF-16 for Windows functions.
fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

impl Document {
    fn from_raw(raw: *mut ffi::pdf_document) -> Result<Self> {
        let raw = NonNull::new(raw).ok_or_else(|| Error::new("no document"))?;
        let disk = NonNull::new(unsafe { ffi::kk_new_disk_state() }).expect("out of memory");
        Ok(Self { raw, disk, _not_sync: PhantomData })
    }

    pub(crate) fn raw(&self) -> *mut ffi::pdf_document {
        self.raw.as_ptr()
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_changes(path, 0, &[])
    }

    /// Opens an independent copy of a document with unsaved changes: the first `file_len` bytes of the
    /// file followed by the result of [`Document::changes`].
    pub fn open_with_changes(path: &Path, file_len: i64, changes: &[u8]) -> Result<Self> {
        let mut raw = null_mut();
        let path = wide(path);
        check(unsafe { ffi::kk_open(ctx(), path.as_ptr(), file_len, changes.as_ptr(), changes.len(), &mut raw) })?;
        Self::from_raw(raw)
    }

    pub fn open_memory(data: &[u8]) -> Result<Self> {
        let mut raw = null_mut();
        check(unsafe { ffi::kk_open_memory(ctx(), data.as_ptr(), data.len(), &mut raw) })?;
        Self::from_raw(raw)
    }

    /// An empty document without pages.
    pub fn create() -> Result<Self> {
        let mut raw = null_mut();
        check(unsafe { ffi::kk_create(ctx(), &mut raw) })?;
        Self::from_raw(raw)
    }

    /// Frees parsed objects that are not in use. Only for documents without changes.
    pub fn minimize(&self) {
        unsafe { ffi::kk_minimize(ctx(), self.raw()) }
    }

    pub fn needs_password(&self) -> bool {
        unsafe { ffi::kk_needs_password(ctx(), self.raw()) != 0 }
    }

    pub fn authenticate(&self, password: &str) -> Result<bool> {
        let password = cstring(password)?;
        Ok(unsafe { ffi::kk_authenticate(ctx(), self.raw(), password.as_ptr()) != 0 })
    }

    pub fn info(&self) -> Result<DocInfo> {
        let mut i = ffi::kk_doc_info::default();
        check(unsafe { ffi::kk_document_info(ctx(), self.raw(), &mut i) })?;
        Ok(DocInfo {
            version: i.version,
            was_repaired: i.was_repaired != 0,
            can_save_incrementally: i.can_save_incrementally != 0,
            is_encrypted: i.is_encrypted != 0,
            object_count: i.object_count.max(0) as usize,
            file_size: i.file_size,
        })
    }

    // ---- pages ----

    pub fn page_count(&self) -> Result<usize> {
        let mut n = 0;
        check(unsafe { ffi::kk_count_pages(ctx(), self.raw(), &mut n) })?;
        Ok(n.max(0) as usize)
    }

    /// Sizes and object numbers of `count` pages starting with `first`.
    pub fn page_infos(&self, first: usize, count: usize) -> Result<Vec<PageInfo>> {
        let mut v = vec![PageInfo::default(); count];
        check(unsafe { ffi::kk_page_infos(ctx(), self.raw(), first as i32, count as i32, v.as_mut_ptr()) })?;
        Ok(v)
    }

    pub fn page_info(&self, index: usize) -> Result<PageInfo> {
        Ok(self.page_infos(index, 1)?[0])
    }

    /// Interprets a page. `flags`: [`LIST_ANNOTS`], [`LIST_WIDGETS`].
    pub fn page_list(&self, index: usize, flags: i32, cookie: Option<&Cookie>) -> Result<DisplayList> {
        let mut raw = null_mut();
        let mut stats = ListStats::default();
        check(unsafe {
            ffi::kk_page_list(ctx(), self.raw(), index as i32, flags, cookie_ptr(cookie), &mut raw, &mut stats)
        })?;
        let raw = NonNull::new(raw).ok_or_else(|| Error::new("no display list"))?;
        Ok(DisplayList { raw, stats })
    }

    pub fn page_text(&self, index: usize, cookie: Option<&Cookie>) -> Result<PageText> {
        let mut t = ffi::kk_text { chars: null_mut(), char_count: 0, lines: null_mut(), line_count: 0 };
        check(unsafe { ffi::kk_page_text(ctx(), self.raw(), index as i32, cookie_ptr(cookie), &mut t) })?;
        let chars = take_array(t.chars, t.char_count);
        let lines = take_array(t.lines, t.line_count);
        Ok(PageText {
            chars: chars
                .iter()
                .map(|c| Char { c: char::from_u32(c.c).unwrap_or(char::REPLACEMENT_CHARACTER), quad: c.quad })
                .collect(),
            lines: lines
                .iter()
                .map(|l| TextLine {
                    first: l.first as usize,
                    count: l.count as usize,
                    block: l.block,
                    dir: l.dir,
                    bbox: l.bbox,
                })
                .collect(),
        })
    }

    pub fn page_links(&self, index: usize) -> Result<Vec<Link>> {
        let (mut ptr, mut n) = (null_mut(), 0);
        check(unsafe { ffi::kk_page_links(ctx(), self.raw(), index as i32, &mut ptr, &mut n) })?;
        Ok(take_array(ptr, n)
            .iter()
            .map(|l| Link {
                rect: l.rect,
                page: (l.page >= 0).then_some((l.page as usize, l.y)),
                uri: unsafe { CStr::from_ptr(l.uri.as_ptr()) }.to_string_lossy().into_owned(),
            })
            .collect())
    }

    pub fn outline(&self) -> Result<Vec<OutlineItem>> {
        let mut o = ffi::kk_outline { items: null_mut(), count: 0, titles: ffi::kk_bytes::default() };
        check(unsafe { ffi::kk_load_outline(ctx(), self.raw(), &mut o) })?;
        let items = take_array(o.items, o.count);
        let titles = take_bytes(o.titles);
        Ok(items
            .iter()
            .map(|i| {
                let text = titles.get(i.title..).unwrap_or_default();
                let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
                OutlineItem {
                    title: String::from_utf8_lossy(&text[..end]).into_owned(),
                    depth: i.depth.max(0) as usize,
                    page: (i.page >= 0).then_some(i.page as usize),
                    y: i.y,
                    is_open: i.is_open != 0,
                }
            })
            .collect())
    }

    // ---- saving and history ----

    /// Whether the document differs from the file on disk. Undoing everything gives `false` again.
    pub fn has_changes(&self) -> Result<bool> {
        let mut v = 0;
        check(unsafe { ffi::kk_has_changes(ctx(), self.raw(), self.disk.as_ptr(), &mut v) })?;
        Ok(v != 0)
    }

    /// Appends the changes to the file the document was opened from and returns the number of added
    /// bytes. Undo keeps working across saves. A failed save leaves the file as it was.
    pub fn save_changes(&self, path: &Path, progress: Option<&SaveProgress>) -> Result<u64> {
        let path = wide(path);
        self.write_changes(path.as_ptr(), null_mut(), progress)
    }

    /// The bytes [`Document::save_changes`] would append, without touching the file.
    pub fn changes(&self) -> Result<Vec<u8>> {
        let mut bytes = ffi::kk_bytes::default();
        self.write_changes(null(), &mut bytes, None)?;
        Ok(take_bytes(bytes))
    }

    fn write_changes(
        &self,
        path: *const u16,
        memory: *mut ffi::kk_bytes,
        progress: Option<&SaveProgress>,
    ) -> Result<u64> {
        let progress = progress.map_or(null(), |p| p as *const SaveProgress);
        let mut written = 0;
        check(unsafe {
            ffi::kk_save_changes(ctx(), self.raw(), self.disk.as_ptr(), path, memory, progress, &mut written)
        })?;
        Ok(written.max(0) as u64)
    }

    /// Writes a complete new file. This reorganises the document in memory: call it on a copy made with
    /// [`Document::open_with_changes`] and drop the copy afterwards.
    pub fn save_full(&self, path: &Path, options: &SaveOptions, progress: Option<&SaveProgress>) -> Result<()> {
        let path = wide(path);
        let (mode, user, owner) = match &options.encryption {
            Encryption::Keep => (unsafe { ffi::kk_encrypt_keep() }, None, None),
            Encryption::Remove => (unsafe { ffi::kk_encrypt_none() }, None, None),
            Encryption::Aes256 { user_password, owner_password } => {
                (unsafe { ffi::kk_encrypt_aes256() }, Some(cstring(user_password)?), Some(cstring(owner_password)?))
            }
        };
        let o = ffi::kk_save_options {
            garbage: options.garbage,
            compress: options.compress as i32,
            use_object_streams: options.use_object_streams as i32,
            encrypt: mode,
            permissions: -1,
            owner_password: owner.as_ref().map_or(null(), |s| s.as_ptr()),
            user_password: user.as_ref().map_or(null(), |s| s.as_ptr()),
        };
        let progress = progress.map_or(null(), |p| p as *const SaveProgress);
        check(unsafe { ffi::kk_save_full(ctx(), self.raw(), path.as_ptr(), &o, progress) })
    }

    /// Turns on undo history. From now on every change must happen inside an operation.
    pub fn enable_journal(&self) -> Result<()> {
        check(unsafe { ffi::kk_enable_journal(ctx(), self.raw()) })
    }

    pub fn begin_operation(&self, title: &str) -> Result<()> {
        let title = cstring(title)?;
        check(unsafe { ffi::kk_begin_operation(ctx(), self.raw(), title.as_ptr()) })
    }

    pub fn end_operation(&self) -> Result<()> {
        check(unsafe { ffi::kk_end_operation(ctx(), self.raw()) })
    }

    pub fn abandon_operation(&self) -> Result<()> {
        check(unsafe { ffi::kk_abandon_operation(ctx(), self.raw()) })
    }

    /// Runs `f` as one undoable step; any error rolls the document back.
    pub fn operation<T>(&self, title: &str, f: impl FnOnce(&Document) -> Result<T>) -> Result<T> {
        self.begin_operation(title)?;
        match f(self) {
            Ok(v) => {
                self.end_operation()?;
                Ok(v)
            }
            Err(e) => {
                self.abandon_operation()?;
                Err(e)
            }
        }
    }

    pub fn undo(&self) -> Result<()> {
        check(unsafe { ffi::kk_undo(ctx(), self.raw()) })
    }

    pub fn redo(&self) -> Result<()> {
        check(unsafe { ffi::kk_redo(ctx(), self.raw()) })
    }

    /// Current position in the history and the total number of steps.
    pub fn undo_state(&self) -> Result<(usize, usize)> {
        let (mut position, mut steps) = (0, 0);
        check(unsafe { ffi::kk_undo_state(ctx(), self.raw(), &mut position, &mut steps) })?;
        Ok((position.max(0) as usize, steps.max(0) as usize))
    }

    // ---- objects ----

    pub fn trailer(&self) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_trailer(ctx(), self.raw(), out) })
    }

    pub fn page_object(&self, index: usize) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_page_object(ctx(), self.raw(), index as i32, out) })
    }

    pub fn object(&self, number: i32) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_object_by_number(ctx(), self.raw(), number, out) })
    }

    pub fn new_array(&self) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_array(ctx(), self.raw(), out) })
    }

    pub fn new_dict(&self) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_dict(ctx(), self.raw(), out) })
    }

    pub fn new_int(&self, v: i64) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_int(ctx(), v, out) })
    }

    pub fn new_real(&self, v: f32) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_real(ctx(), v, out) })
    }

    pub fn new_bool(&self, v: bool) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_bool(ctx(), v as i32, out) })
    }

    pub fn new_name(&self, v: &str) -> Result<Obj<'_>> {
        let v = cstring(v)?;
        Obj::fetch(|out| unsafe { ffi::kk_new_name(ctx(), v.as_ptr(), out) })
    }

    /// Binary string.
    pub fn new_string(&self, v: &[u8]) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_new_string(ctx(), v.as_ptr().cast(), v.len(), out) })
    }

    /// Human-readable string, encoded as PDF requires.
    pub fn new_text(&self, v: &str) -> Result<Obj<'_>> {
        let v = cstring(v)?;
        Obj::fetch(|out| unsafe { ffi::kk_new_text_string(ctx(), v.as_ptr(), out) })
    }

    /// Gives an object its own number and returns a reference to it.
    pub fn add_object(&self, obj: &Obj) -> Result<Obj<'_>> {
        Obj::fetch(|out| unsafe { ffi::kk_add_object(ctx(), self.raw(), obj.raw(), out) })
    }

    /// Adds a stream object. With `compressed` the data must already match `/Filter` in `dict`.
    pub fn add_stream(&self, data: &[u8], dict: Option<&Obj>, compressed: bool) -> Result<Obj<'_>> {
        let dict = dict.map_or(null_mut(), |d| d.raw());
        Obj::fetch(|out| unsafe {
            ffi::kk_add_stream(ctx(), self.raw(), data.as_ptr(), data.len(), dict, compressed as i32, out)
        })
    }

    pub fn update_stream(&self, obj: &Obj, data: &[u8], compressed: bool) -> Result<()> {
        check(unsafe {
            ffi::kk_update_stream(ctx(), self.raw(), obj.raw(), data.as_ptr(), data.len(), compressed as i32)
        })
    }
}

/// A page turned into drawing commands; independent of the document it came from.
pub struct DisplayList {
    raw: NonNull<ffi::fz_display_list>,
    stats: ListStats,
}

// The list is never modified after creation and its reference counter is protected by MuPDF's locks.
unsafe impl Send for DisplayList {}
unsafe impl Sync for DisplayList {}

impl Drop for DisplayList {
    fn drop(&mut self) {
        unsafe { ffi::kk_drop_list(ctx(), self.raw.as_ptr()) }
    }
}

impl DisplayList {
    pub fn stats(&self) -> &ListStats {
        &self.stats
    }

    /// Draws the pixel rectangle at (`x`, `y`) of the page transformed by `matrix` into RGBA pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        matrix: &Matrix,
        x: i32,
        y: i32,
        width: usize,
        height: usize,
        rgba: &mut [u8],
        cookie: Option<&Cookie>,
    ) -> Result<()> {
        assert_eq!(rgba.len(), width * height * 4);
        if width == 0 || height == 0 {
            return Ok(());
        }
        check(unsafe {
            ffi::kk_render(
                ctx(),
                self.raw.as_ptr(),
                matrix,
                x,
                y,
                width as i32,
                height as i32,
                rgba.as_mut_ptr(),
                cookie_ptr(cookie),
            )
        })
    }
}
