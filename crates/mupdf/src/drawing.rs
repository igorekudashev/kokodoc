//! A vector display list built from shapes, without a PDF document.

use crate::{DisplayList, FontFile, ListStats, Matrix, Point, Result, check, ctx, ffi};
use std::{ffi::c_void, ptr::null_mut};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PositionedGlyph {
    pub at: Point,
    pub gid: u32,
    pub unicode: u32,
}

/// Single-threaded until finish. Colors are straight ARGB, zero means no paint.
pub struct Drawing {
    list: *mut ffi::fz_display_list,
    device: *mut c_void,
    stats: ListStats,
}

impl Drop for Drawing {
    fn drop(&mut self) {
        unsafe {
            ffi::kk_drawing_drop(ctx(), self.device);
            if !self.list.is_null() {
                ffi::kk_drop_list(ctx(), self.list);
            }
        }
    }
}

impl Drawing {
    pub fn new() -> Result<Self> {
        let mut d = Self { list: null_mut(), device: null_mut(), stats: ListStats::default() };
        check(unsafe { ffi::kk_drawing_new(ctx(), &mut d.list, &mut d.device) })?;
        Ok(d)
    }

    pub fn path(&mut self, points: &[Point], fill: u32, line: u32, width: f32, dashed: bool) -> Result<()> {
        self.stats.paths += 1;
        self.stats.memory += 256 + points.len() as u64 * 12;
        check(unsafe {
            ffi::kk_drawing_path(ctx(), self.device, points.as_ptr(), points.len(), fill, line, width, dashed as i32)
        })
    }

    pub fn text(&mut self, font: &FontFile, matrix: &Matrix, color: u32, glyphs: &[PositionedGlyph]) -> Result<()> {
        self.stats.texts += 1;
        self.stats.memory += 256 + glyphs.len() as u64 * 32;
        check(unsafe {
            ffi::kk_drawing_text(ctx(), self.device, font.raw, matrix, color, glyphs.as_ptr(), glyphs.len())
        })
    }

    pub fn image(&mut self, matrix: &Matrix, data: &[u8]) -> Result<[u32; 2]> {
        let mut size = [0; 2];
        check(unsafe {
            ffi::kk_drawing_image(ctx(), self.device, matrix, data.as_ptr(), data.len(), size.as_mut_ptr())
        })?;
        self.stats.images += 1;
        self.stats.memory += data.len() as u64;
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        self.stats.image_pixels += pixels;
        self.stats.largest_image = self.stats.largest_image.max(pixels);
        Ok(size)
    }

    pub fn finish(mut self, transparent: bool) -> Result<DisplayList> {
        check(unsafe { ffi::kk_drawing_close(ctx(), self.device) })?;
        DisplayList::new(std::mem::replace(&mut self.list, null_mut()), self.stats, transparent)
    }
}
