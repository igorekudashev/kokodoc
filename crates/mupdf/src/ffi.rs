//! Raw declarations of the C shim (`shim/*.c`). Keep in sync with the C side by hand: the interface
//! is small, and this way the build needs no libclang.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_uint, c_void};

#[repr(C)]
pub struct fz_context {
    _private: [u8; 0],
}
#[repr(C)]
pub struct pdf_document {
    _private: [u8; 0],
}
#[repr(C)]
pub struct pdf_obj {
    _private: [u8; 0],
}
#[repr(C)]
pub struct fz_display_list {
    _private: [u8; 0],
}
#[repr(C)]
pub struct pdf_font_desc {
    _private: [u8; 0],
}
#[repr(C)]
pub struct fz_font {
    _private: [u8; 0],
}
#[repr(C)]
pub struct kk_disk_state {
    _private: [u8; 0],
}

use crate::geometry::{Matrix, Point, Quad, Rect};

#[repr(C)]
pub struct fz_cookie {
    pub abort: c_int,
    pub progress: c_int,
    pub progress_max: usize,
    pub errors: c_int,
    pub incomplete: c_int,
}

#[repr(C)]
pub struct kk_bytes {
    pub data: *mut u8,
    pub len: usize,
}

impl Default for kk_bytes {
    fn default() -> Self {
        Self { data: std::ptr::null_mut(), len: 0 }
    }
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct kk_doc_info {
    pub version: c_int,
    pub was_repaired: c_int,
    pub can_save_incrementally: c_int,
    pub is_encrypted: c_int,
    pub object_count: c_int,
    pub file_size: i64,
}

#[repr(C)]
pub struct kk_save_options {
    pub garbage: c_int,
    pub compress: c_int,
    pub use_object_streams: c_int,
    pub encrypt: c_int,
    pub permissions: c_int,
    pub owner_password: *const c_char,
    pub user_password: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct kk_image_info {
    /// Pixels as stored in the file.
    pub width: c_int,
    pub height: c_int,
    pub xres: c_int,
    pub yres: c_int,
    /// Turns the stored picture upright; unit square, y down.
    pub orientation: Matrix,
}

#[repr(C)]
#[derive(Debug, Default)]
pub struct kk_save_progress {
    pub written: std::sync::atomic::AtomicI64,
    pub cancel: std::sync::atomic::AtomicI32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kk_page_info {
    pub object: c_int,
    pub rotate: c_int,
    pub width: f32,
    pub height: f32,
    pub to_view: Matrix,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kk_list_stats {
    pub paths: u32,
    pub texts: u32,
    pub images: u32,
    pub shades: u32,
    pub image_pixels: u64,
    pub largest_image: u64,
    pub memory: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_char {
    pub c: u32,
    pub quad: Quad,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_text_line {
    pub first: u32,
    pub count: u32,
    pub block: u32,
    pub dir: Point,
    pub bbox: Rect,
}

#[repr(C)]
pub struct kk_text {
    pub chars: *mut kk_char,
    pub char_count: usize,
    pub lines: *mut kk_text_line,
    pub line_count: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_outline_item {
    pub depth: c_int,
    pub page: c_int,
    pub y: f32,
    pub is_open: c_int,
    pub title: usize,
}

#[repr(C)]
pub struct kk_outline {
    pub items: *mut kk_outline_item,
    pub count: usize,
    pub titles: kk_bytes,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_link {
    pub rect: Rect,
    pub page: c_int,
    pub y: f32,
    pub uri: [c_char; 512],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_font_info {
    pub name: [c_char; 128],
    pub ascent: f32,
    pub descent: f32,
    pub bbox: Rect,
    pub is_mono: c_int,
    pub is_serif: c_int,
    pub is_bold: c_int,
    pub is_italic: c_int,
    pub is_embedded: c_int,
    pub is_type3: c_int,
    pub is_vertical: c_int,
    pub code_bytes: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct kk_fontfile_info {
    pub postscript_name: [c_char; 128],
    pub ascent: f32,
    pub descent: f32,
    pub bbox: Rect,
    pub is_cff: c_int,
    pub glyph_count: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct kk_glyph {
    pub code: u32,
    pub cid: u32,
    pub ucs: [u32; 4],
    pub code_len: u8,
    pub is_word_space: u8,
    pub width: f32,
    pub vx: f32,
    pub vy: f32,
    pub vw: f32,
}

#[repr(C)]
pub struct kk_font_match {
    pub path: [c_char; 1024],
    pub index: c_int,
    pub is_bold: c_int,
    pub is_italic: c_int,
}

type Ctx = *mut fz_context;
type Doc = *mut pdf_document;
type Obj = *mut pdf_obj;
type List = *mut fz_display_list;
type Font = *mut pdf_font_desc;

unsafe extern "C" {
    // kk_core.c
    pub fn kk_last_error() -> *const c_char;
    pub fn kk_free(p: *mut c_void);
    pub fn kk_new_context(store_max: usize) -> Ctx;
    pub fn kk_clone_context(ctx: Ctx) -> Ctx;
    pub fn kk_drop_context(ctx: Ctx);
    pub fn kk_shrink_store(ctx: Ctx, percent: c_uint);
    pub fn kk_open(
        ctx: Ctx,
        path: *const u16,
        file_len: i64,
        tail: *const u8,
        tail_len: usize,
        tail_path: *const u16,
        out: *mut Doc,
    ) -> c_int;
    pub fn kk_attach_file(ctx: Ctx, doc: Doc, path: *const u16, lock: c_int, base: *mut i64) -> c_int;
    pub fn kk_release_attached_files(ctx: Ctx, doc: Doc, saved: Doc) -> c_int;
    pub fn kk_has_attached_files(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_open_memory(ctx: Ctx, data: *const u8, len: usize, out: *mut Doc) -> c_int;
    pub fn kk_drop_document(ctx: Ctx, doc: Doc);
    pub fn kk_repair(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_minimize(ctx: Ctx, doc: Doc);
    pub fn kk_needs_password(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_authenticate(ctx: Ctx, doc: Doc, password: *const c_char) -> c_int;
    pub fn kk_document_info(ctx: Ctx, doc: Doc, out: *mut kk_doc_info) -> c_int;
    pub fn kk_enable_journal(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_begin_operation(ctx: Ctx, doc: Doc, title: *const c_char) -> c_int;
    pub fn kk_end_operation(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_abandon_operation(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_undo(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_redo(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_undo_state(ctx: Ctx, doc: Doc, position: *mut c_int, steps: *mut c_int) -> c_int;

    // kk_save.c
    pub fn kk_encrypt_keep() -> c_int;
    pub fn kk_encrypt_none() -> c_int;
    pub fn kk_encrypt_aes256() -> c_int;
    pub fn kk_save_full(
        ctx: Ctx,
        doc: Doc,
        path: *const u16,
        options: *const kk_save_options,
        progress: *const kk_save_progress,
    ) -> c_int;
    pub fn kk_new_disk_state() -> *mut kk_disk_state;
    pub fn kk_drop_disk_state(ctx: Ctx, disk: *mut kk_disk_state);
    pub fn kk_save_changes(
        ctx: Ctx,
        doc: Doc,
        disk: *mut kk_disk_state,
        path: *const u16,
        separate: c_int,
        memory: *mut kk_bytes,
        progress: *const kk_save_progress,
        written: *mut i64,
    ) -> c_int;
    pub fn kk_has_changes(ctx: Ctx, doc: Doc, disk: *const kk_disk_state, out: *mut c_int) -> c_int;

    // kk_drawing.c
    pub fn kk_drawing_new(ctx: Ctx, list: *mut List, dev: *mut *mut c_void) -> c_int;
    pub fn kk_drawing_path(
        ctx: Ctx,
        dev: *mut c_void,
        points: *const Point,
        len: usize,
        fill: u32,
        line: u32,
        width: f32,
        dashed: c_int,
    ) -> c_int;
    pub fn kk_drawing_text(
        ctx: Ctx,
        dev: *mut c_void,
        font: *mut fz_font,
        matrix: *const Matrix,
        color: u32,
        glyphs: *const crate::PositionedGlyph,
        len: usize,
    ) -> c_int;
    pub fn kk_drawing_image(
        ctx: Ctx,
        dev: *mut c_void,
        matrix: *const Matrix,
        data: *const u8,
        len: usize,
        size: *mut u32,
    ) -> c_int;
    pub fn kk_drawing_close(ctx: Ctx, dev: *mut c_void) -> c_int;
    pub fn kk_drawing_drop(ctx: Ctx, dev: *mut c_void);

    // kk_render.c
    pub fn kk_count_pages(ctx: Ctx, doc: Doc, out: *mut c_int) -> c_int;
    pub fn kk_page_infos(ctx: Ctx, doc: Doc, first: c_int, count: c_int, out: *mut kk_page_info) -> c_int;
    pub fn kk_page_list(
        ctx: Ctx,
        doc: Doc,
        index: c_int,
        flags: c_int,
        cookie: *mut fz_cookie,
        out: *mut List,
        stats: *mut kk_list_stats,
    ) -> c_int;
    pub fn kk_content_list(
        ctx: Ctx,
        doc: Doc,
        data: *const u8,
        len: usize,
        resources: *mut pdf_obj,
        ctm: *const Matrix,
        out: *mut List,
        stats: *mut kk_list_stats,
    ) -> c_int;
    pub fn kk_drop_list(ctx: Ctx, list: List);
    pub fn kk_set_min_line_width(ctx: Ctx, width: f32);
    pub fn kk_render(
        ctx: Ctx,
        list: List,
        clear: c_int,
        ctm: *const Matrix,
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        rgba: *mut u8,
        cookie: *mut fz_cookie,
    ) -> c_int;
    pub fn kk_page_text(ctx: Ctx, doc: Doc, index: c_int, cookie: *mut fz_cookie, out: *mut kk_text) -> c_int;
    pub fn kk_load_outline(ctx: Ctx, doc: Doc, out: *mut kk_outline) -> c_int;
    pub fn kk_page_links(ctx: Ctx, doc: Doc, index: c_int, out: *mut *mut kk_link, count: *mut usize) -> c_int;

    // kk_objects.c
    pub fn kk_obj_drop(ctx: Ctx, obj: Obj);
    pub fn kk_obj_keep(ctx: Ctx, obj: Obj) -> Obj;
    pub fn kk_trailer(ctx: Ctx, doc: Doc, out: *mut Obj) -> c_int;
    pub fn kk_page_object(ctx: Ctx, doc: Doc, index: c_int, out: *mut Obj) -> c_int;
    pub fn kk_object_by_number(ctx: Ctx, doc: Doc, num: c_int, out: *mut Obj) -> c_int;
    pub fn kk_obj_kind(ctx: Ctx, obj: Obj) -> c_int;
    pub fn kk_obj_num(ctx: Ctx, obj: Obj) -> c_int;
    pub fn kk_obj_is_stream(ctx: Ctx, obj: Obj) -> c_int;
    pub fn kk_obj_int(ctx: Ctx, obj: Obj, out: *mut i64) -> c_int;
    pub fn kk_obj_real(ctx: Ctx, obj: Obj, out: *mut f32) -> c_int;
    pub fn kk_obj_bool(ctx: Ctx, obj: Obj, out: *mut c_int) -> c_int;
    pub fn kk_obj_name(ctx: Ctx, obj: Obj, out: *mut *const c_char) -> c_int;
    pub fn kk_obj_string(ctx: Ctx, obj: Obj, out: *mut *const c_char, len: *mut usize) -> c_int;
    pub fn kk_obj_text(ctx: Ctx, obj: Obj, out: *mut *const c_char) -> c_int;
    pub fn kk_array_len(ctx: Ctx, obj: Obj, out: *mut c_int) -> c_int;
    pub fn kk_array_get(ctx: Ctx, obj: Obj, index: c_int, out: *mut Obj) -> c_int;
    pub fn kk_dict_len(ctx: Ctx, obj: Obj, out: *mut c_int) -> c_int;
    pub fn kk_dict_entry(ctx: Ctx, obj: Obj, index: c_int, key: *mut *const c_char, value: *mut Obj) -> c_int;
    pub fn kk_dict_get(ctx: Ctx, obj: Obj, key: *const c_char, inheritable: c_int, out: *mut Obj) -> c_int;
    pub fn kk_obj_print(ctx: Ctx, obj: Obj, out: *mut kk_bytes) -> c_int;
    pub fn kk_new_bool(ctx: Ctx, v: c_int, out: *mut Obj) -> c_int;
    pub fn kk_new_int(ctx: Ctx, v: i64, out: *mut Obj) -> c_int;
    pub fn kk_new_real(ctx: Ctx, v: f32, out: *mut Obj) -> c_int;
    pub fn kk_new_name(ctx: Ctx, v: *const c_char, out: *mut Obj) -> c_int;
    pub fn kk_new_string(ctx: Ctx, v: *const c_char, len: usize, out: *mut Obj) -> c_int;
    pub fn kk_new_text_string(ctx: Ctx, v: *const c_char, out: *mut Obj) -> c_int;
    pub fn kk_new_array(ctx: Ctx, doc: Doc, out: *mut Obj) -> c_int;
    pub fn kk_new_dict(ctx: Ctx, doc: Doc, out: *mut Obj) -> c_int;
    pub fn kk_copy(ctx: Ctx, v: Obj, out: *mut Obj) -> c_int;
    pub fn kk_array_push(ctx: Ctx, array: Obj, v: Obj) -> c_int;
    pub fn kk_array_put(ctx: Ctx, array: Obj, i: c_int, v: Obj) -> c_int;
    pub fn kk_array_insert(ctx: Ctx, array: Obj, i: c_int, v: Obj) -> c_int;
    pub fn kk_array_delete(ctx: Ctx, array: Obj, i: c_int) -> c_int;
    pub fn kk_dict_put(ctx: Ctx, dict: Obj, key: *const c_char, v: Obj) -> c_int;
    pub fn kk_dict_del(ctx: Ctx, dict: Obj, key: *const c_char) -> c_int;
    pub fn kk_add_object(ctx: Ctx, doc: Doc, obj: Obj, out: *mut Obj) -> c_int;
    pub fn kk_load_stream(ctx: Ctx, obj: Obj, raw: c_int, out: *mut kk_bytes) -> c_int;
    pub fn kk_write_stream(ctx: Ctx, obj: Obj, path: *const u16, progress: *const kk_save_progress) -> c_int;
    pub fn kk_add_stream(
        ctx: Ctx,
        doc: Doc,
        data: *const u8,
        len: usize,
        dict: Obj,
        compressed: c_int,
        out: *mut Obj,
    ) -> c_int;
    pub fn kk_update_stream(ctx: Ctx, doc: Doc, obj: Obj, data: *const u8, len: usize, compressed: c_int) -> c_int;

    // kk_pages.c, kk_graft.c
    pub fn kk_remove_pages(ctx: Ctx, doc: Doc, marked: *const u8, count: c_int) -> c_int;
    pub fn kk_move_pages(ctx: Ctx, doc: Doc, marked: *const u8, count: c_int, before: c_int) -> c_int;
    pub fn kk_insert_pages(ctx: Ctx, doc: Doc, at: c_int, pages: *const Obj, n: c_int) -> c_int;
    pub fn kk_copy_pages(
        ctx: Ctx,
        dst: Doc,
        at: c_int,
        src: Doc,
        base: i64,
        pages: *const c_int,
        n: c_int,
        title: *const c_char,
    ) -> c_int;
    pub fn kk_forget_removed_pages(ctx: Ctx, doc: Doc) -> c_int;
    pub fn kk_encode_jpeg(
        ctx: Ctx,
        rgb: *const u8,
        width: c_int,
        height: c_int,
        quality: c_int,
        out: *mut kk_bytes,
    ) -> c_int;
    pub fn kk_add_image(
        ctx: Ctx,
        doc: Doc,
        data: *const u8,
        len: usize,
        out: *mut Obj,
        info: *mut kk_image_info,
    ) -> c_int;

    // kk_fonts.c
    pub fn kk_font_load(ctx: Ctx, doc: Doc, dict: Obj, resources: Obj, out: *mut Font) -> c_int;
    pub fn kk_font_drop(ctx: Ctx, font: Font);
    pub fn kk_font_get_info(ctx: Ctx, font: Font, out: *mut kk_font_info) -> c_int;
    pub fn kk_font_decode(
        ctx: Ctx,
        font: Font,
        s: *const u8,
        len: usize,
        out: *mut kk_glyph,
        count: *mut usize,
    ) -> c_int;
    pub fn kk_font_code_table(ctx: Ctx, font: Font, out: *mut *mut kk_glyph, count: *mut usize) -> c_int;
    pub fn kk_font_has_shape(ctx: Ctx, font: Font, cid: c_int) -> c_int;
    pub fn kk_fontfile_open(ctx: Ctx, path: *const c_char, index: c_int, out: *mut *mut fz_font) -> c_int;
    pub fn kk_fontfile_drop(ctx: Ctx, font: *mut fz_font);
    pub fn kk_fontfile_get_info(ctx: Ctx, font: *mut fz_font, out: *mut kk_fontfile_info) -> c_int;
    pub fn kk_fontfile_advance(ctx: Ctx, font: *mut fz_font, gid: c_int) -> f32;
    pub fn kk_fontfile_subset(
        ctx: Ctx,
        font: *mut fz_font,
        gids: *const c_int,
        count: c_int,
        out: *mut kk_bytes,
    ) -> c_int;
    pub fn kk_fontfile_glyph(ctx: Ctx, font: *mut fz_font, unicode: c_int, gid: *mut c_int, advance: *mut f32)
    -> c_int;
}
