//! Fonts of existing PDF text and font files for new text.

use std::ffi::CStr;
use std::marker::PhantomData;
use std::path::Path;
use std::ptr::null_mut;

use crate::document::Document;
use crate::geometry::Rect;
use crate::object::Obj;
use crate::{Error, Result, check, cstring, ctx, ffi, take_array, take_bytes};

/// A font from a page's resources.
pub struct Font<'d> {
    raw: *mut ffi::pdf_font_desc,
    _doc: PhantomData<&'d Document>,
}

impl Drop for Font<'_> {
    fn drop(&mut self) {
        unsafe { ffi::kk_font_drop(ctx(), self.raw) }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FontInfo {
    pub name: String,
    /// Fractions of the font size; `descent` is negative.
    pub ascent: f32,
    pub descent: f32,
    pub bbox: Rect,
    pub mono: bool,
    pub serif: bool,
    pub bold: bool,
    pub italic: bool,
    pub embedded: bool,
    pub type3: bool,
    pub vertical: bool,
    /// Bytes per character code.
    pub code_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Glyph {
    pub code: u32,
    pub code_len: u8,
    pub cid: u32,
    /// First characters of the glyph's Unicode value; zeros fill the rest.
    pub unicode: [u32; 4],
    /// Word spacing applies to this code.
    pub word_space: bool,
    /// Advance for font size 1.
    pub width: f32,
    /// Vertical writing: origin offset and advance for font size 1.
    pub vertical: (f32, f32, f32),
}

impl Glyph {
    fn from_raw(g: &ffi::kk_glyph) -> Self {
        Self {
            code: g.code,
            code_len: g.code_len,
            cid: g.cid,
            unicode: g.ucs,
            word_space: g.is_word_space != 0,
            width: g.width,
            vertical: (g.vx, g.vy, g.vw),
        }
    }

    /// Text of the glyph; ligatures give several characters.
    pub fn text(&self) -> impl Iterator<Item = char> + '_ {
        self.unicode.iter().take_while(|&&u| u != 0).map(|&u| char::from_u32(u).unwrap_or(char::REPLACEMENT_CHARACTER))
    }
}

impl Document {
    /// Loads a font dictionary. `resources` is where it was found. MuPDF caches fonts, so repeated calls
    /// are cheap.
    pub fn load_font(&self, dict: &Obj, resources: Option<&Obj>) -> Result<Font<'_>> {
        let mut raw = null_mut();
        let resources = resources.map_or(null_mut(), |r| r.raw());
        check(unsafe { ffi::kk_font_load(ctx(), self.raw(), dict.raw(), resources, &mut raw) })?;
        if raw.is_null() {
            return Err(Error::new("no font"));
        }
        Ok(Font { raw, _doc: PhantomData })
    }
}

fn path_string(path: &Path) -> Result<std::ffi::CString> {
    cstring(path.to_str().ok_or_else(|| Error::new("font path is not valid Unicode"))?)
}

impl Font<'_> {
    pub fn info(&self) -> Result<FontInfo> {
        let mut i: ffi::kk_font_info = unsafe { std::mem::zeroed() };
        check(unsafe { ffi::kk_font_get_info(ctx(), self.raw, &mut i) })?;
        Ok(FontInfo {
            name: unsafe { CStr::from_ptr(i.name.as_ptr()) }.to_string_lossy().into_owned(),
            ascent: i.ascent,
            descent: i.descent,
            bbox: i.bbox,
            mono: i.is_mono != 0,
            serif: i.is_serif != 0,
            bold: i.is_bold != 0,
            italic: i.is_italic != 0,
            embedded: i.is_embedded != 0,
            type3: i.is_type3 != 0,
            vertical: i.is_vertical != 0,
            code_bytes: i.code_bytes.clamp(1, 4) as usize,
        })
    }

    /// Splits a string shown with this font into glyphs.
    pub fn decode(&self, s: &[u8]) -> Result<Vec<Glyph>> {
        let mut v = vec![ffi::kk_glyph::default(); s.len()];
        let mut n = 0;
        check(unsafe { ffi::kk_font_decode(ctx(), self.raw, s.as_ptr(), s.len(), v.as_mut_ptr(), &mut n) })?;
        Ok(v[..n].iter().map(Glyph::from_raw).collect())
    }

    /// All character codes with a known Unicode value.
    pub fn code_table(&self) -> Result<Vec<Glyph>> {
        let (mut ptr, mut n) = (null_mut(), 0);
        check(unsafe { ffi::kk_font_code_table(ctx(), self.raw, &mut ptr, &mut n) })?;
        Ok(take_array(ptr, n).iter().map(Glyph::from_raw).collect())
    }

    /// Whether the font program contains a visible shape for the glyph.
    pub fn has_shape(&self, cid: u32) -> bool {
        unsafe { ffi::kk_font_has_shape(ctx(), self.raw, cid as i32) != 0 }
    }
}

/// A font file opened to measure and embed new text.
pub struct FontFile {
    pub(crate) raw: *mut ffi::fz_font,
}

// Reference counted under MuPDF's locks; FreeType access is serialised by MuPDF as well.
unsafe impl Send for FontFile {}
unsafe impl Sync for FontFile {}

impl Drop for FontFile {
    fn drop(&mut self) {
        unsafe { ffi::kk_fontfile_drop(ctx(), self.raw) }
    }
}

impl FontFile {
    pub fn open(path: &Path, index: u32) -> Result<Self> {
        let path = path_string(path)?;
        let mut raw = null_mut();
        check(unsafe { ffi::kk_fontfile_open(ctx(), path.as_ptr(), index as i32, &mut raw) })?;
        Ok(Self { raw })
    }

    /// Glyph number and advance for font size 1; `None` when the font lacks the character.
    pub fn glyph(&self, c: char) -> Option<(u32, f32)> {
        let (mut gid, mut advance) = (0, 0.0);
        check(unsafe { ffi::kk_fontfile_glyph(ctx(), self.raw, c as i32, &mut gid, &mut advance) }).ok()?;
        (gid > 0).then_some((gid as u32, advance))
    }

    pub fn info(&self) -> Result<FontFileInfo> {
        let mut i: ffi::kk_fontfile_info = unsafe { std::mem::zeroed() };
        check(unsafe { ffi::kk_fontfile_get_info(ctx(), self.raw, &mut i) })?;
        Ok(FontFileInfo {
            postscript_name: unsafe { CStr::from_ptr(i.postscript_name.as_ptr()) }.to_string_lossy().into_owned(),
            ascent: i.ascent,
            descent: i.descent,
            bbox: i.bbox,
            cff: i.is_cff != 0,
            glyph_count: i.glyph_count.max(0) as u32,
        })
    }

    /// Advance width of a glyph for font size 1.
    pub fn advance(&self, gid: u32) -> f32 {
        unsafe { ffi::kk_fontfile_advance(ctx(), self.raw, gid as i32) }
    }

    /// Font program with only the given glyphs. Glyph numbers stay the same.
    pub fn subset(&self, glyphs: &std::collections::BTreeSet<u32>) -> Result<Vec<u8>> {
        let mut gids: Vec<i32> = glyphs.iter().map(|&g| g as i32).collect();
        if gids.first() != Some(&0) {
            gids.insert(0, 0);
        }
        let mut bytes = ffi::kk_bytes::default();
        check(unsafe { ffi::kk_fontfile_subset(ctx(), self.raw, gids.as_ptr(), gids.len() as i32, &mut bytes) })?;
        Ok(take_bytes(bytes))
    }
}

#[derive(Clone, Debug)]
pub struct FontFileInfo {
    pub postscript_name: String,
    /// Fractions of the font size; `descent` is negative.
    pub ascent: f32,
    pub descent: f32,
    pub bbox: Rect,
    /// PostScript outlines (.otf) instead of TrueType ones.
    pub cff: bool,
    pub glyph_count: u32,
}
