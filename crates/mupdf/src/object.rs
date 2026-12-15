//! PDF objects: numbers, names, strings, arrays, dictionaries and streams.

use std::ffi::CStr;
use std::marker::PhantomData;
use std::path::Path;
use std::ptr::null_mut;

use crate::document::{Document, SaveProgress, wide};
use crate::geometry::{Matrix, Rect};
use crate::{Error, Result, check, cstring, ctx, ffi, take_bytes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Null,
    Bool,
    Int,
    Real,
    String,
    Name,
    Array,
    Dict,
}

/// An owned reference to an object. Indirect references are followed automatically when reading.
pub struct Obj<'d> {
    raw: *mut ffi::pdf_obj,
    _doc: PhantomData<&'d Document>,
}

impl Drop for Obj<'_> {
    fn drop(&mut self) {
        unsafe { ffi::kk_obj_drop(ctx(), self.raw) }
    }
}

impl Clone for Obj<'_> {
    fn clone(&self) -> Self {
        Self { raw: unsafe { ffi::kk_obj_keep(ctx(), self.raw) }, _doc: PhantomData }
    }
}

impl std::fmt::Debug for Obj<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.print())
    }
}

impl<'d> Obj<'d> {
    pub(crate) fn raw(&self) -> *mut ffi::pdf_obj {
        self.raw
    }

    pub(crate) fn fetch(f: impl FnOnce(*mut *mut ffi::pdf_obj) -> i32) -> Result<Obj<'d>> {
        let mut raw = null_mut();
        check(f(&mut raw))?;
        Ok(Obj { raw, _doc: PhantomData })
    }

    fn fetch_optional(f: impl FnOnce(*mut *mut ffi::pdf_obj) -> i32) -> Option<Obj<'d>> {
        Self::fetch(f).ok().filter(|o| !o.raw.is_null())
    }

    pub fn kind(&self) -> Kind {
        match unsafe { ffi::kk_obj_kind(ctx(), self.raw) } {
            1 => Kind::Bool,
            2 => Kind::Int,
            3 => Kind::Real,
            4 => Kind::String,
            5 => Kind::Name,
            6 => Kind::Array,
            7 => Kind::Dict,
            _ => Kind::Null,
        }
    }

    pub fn is_dict(&self) -> bool {
        self.kind() == Kind::Dict
    }
    pub fn is_array(&self) -> bool {
        self.kind() == Kind::Array
    }
    pub fn is_name(&self, name: &str) -> bool {
        self.as_name().is_some_and(|n| n == name)
    }
    pub fn is_stream(&self) -> bool {
        unsafe { ffi::kk_obj_is_stream(ctx(), self.raw) != 0 }
    }
    /// Object number, or `None` for an object written in place.
    pub fn number(&self) -> Option<i32> {
        Some(unsafe { ffi::kk_obj_num(ctx(), self.raw) }).filter(|&n| n > 0)
    }

    // ---- scalar values ----

    fn is_number(&self) -> bool {
        matches!(self.kind(), Kind::Int | Kind::Real)
    }
    pub fn as_int(&self) -> Option<i64> {
        let mut v = 0;
        (self.is_number() && check(unsafe { ffi::kk_obj_int(ctx(), self.raw, &mut v) }).is_ok()).then_some(v)
    }
    pub fn as_real(&self) -> Option<f32> {
        let mut v = 0.0;
        (self.is_number() && check(unsafe { ffi::kk_obj_real(ctx(), self.raw, &mut v) }).is_ok()).then_some(v)
    }
    pub fn as_bool(&self) -> Option<bool> {
        let mut v = 0;
        let ok = self.kind() == Kind::Bool && check(unsafe { ffi::kk_obj_bool(ctx(), self.raw, &mut v) }).is_ok();
        ok.then_some(v != 0)
    }
    pub fn as_name(&self) -> Option<String> {
        if self.kind() != Kind::Name {
            return None;
        }
        let mut p = std::ptr::null();
        check(unsafe { ffi::kk_obj_name(ctx(), self.raw, &mut p) }).ok()?;
        Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }
    /// Raw bytes of a string object.
    pub fn as_bytes(&self) -> Option<Vec<u8>> {
        if self.kind() != Kind::String {
            return None;
        }
        let (mut p, mut len) = (std::ptr::null(), 0);
        check(unsafe { ffi::kk_obj_string(ctx(), self.raw, &mut p, &mut len) }).ok()?;
        Some(unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) }.to_vec())
    }
    /// A string object as text, whatever encoding it has in the file.
    pub fn as_text(&self) -> Option<String> {
        if self.kind() != Kind::String {
            return None;
        }
        let mut p = std::ptr::null();
        check(unsafe { ffi::kk_obj_text(ctx(), self.raw, &mut p) }).ok()?;
        Some(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
    }
    /// Array of numbers.
    pub fn as_reals(&self) -> Option<Vec<f32>> {
        self.is_array().then(|| self.items().iter().map(|o| o.as_real().unwrap_or(0.0)).collect())
    }
    pub fn as_rect(&self) -> Option<Rect> {
        let v = self.as_reals().filter(|v| v.len() >= 4)?;
        Some(Rect::new(v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])))
    }
    pub fn as_matrix(&self) -> Option<Matrix> {
        let v = self.as_reals().filter(|v| v.len() >= 6)?;
        Some(Matrix::new(v[0], v[1], v[2], v[3], v[4], v[5]))
    }

    // ---- arrays ----

    /// Number of entries of an array or dictionary.
    pub fn len(&self) -> usize {
        let mut n = 0;
        let code = match self.kind() {
            Kind::Array => unsafe { ffi::kk_array_len(ctx(), self.raw, &mut n) },
            Kind::Dict => unsafe { ffi::kk_dict_len(ctx(), self.raw, &mut n) },
            _ => 0,
        };
        if check(code).is_ok() { n.max(0) as usize } else { 0 }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn at(&self, index: usize) -> Option<Obj<'d>> {
        Self::fetch_optional(|out| unsafe { ffi::kk_array_get(ctx(), self.raw, index as i32, out) })
    }
    pub fn items(&self) -> Vec<Obj<'d>> {
        let n = if self.is_array() { self.len() } else { 0 };
        (0..n).filter_map(|i| self.at(i)).collect()
    }
    pub fn push(&self, v: &Obj) -> Result<()> {
        check(unsafe { ffi::kk_array_push(ctx(), self.raw, v.raw) })
    }
    pub fn set_at(&self, index: usize, v: &Obj) -> Result<()> {
        check(unsafe { ffi::kk_array_put(ctx(), self.raw, index as i32, v.raw) })
    }
    pub fn insert(&self, index: usize, v: &Obj) -> Result<()> {
        check(unsafe { ffi::kk_array_insert(ctx(), self.raw, index as i32, v.raw) })
    }
    pub fn remove_at(&self, index: usize) -> Result<()> {
        check(unsafe { ffi::kk_array_delete(ctx(), self.raw, index as i32) })
    }

    // ---- dictionaries ----

    pub fn get(&self, key: &str) -> Option<Obj<'d>> {
        let key = cstring(key).ok()?;
        Self::fetch_optional(|out| unsafe { ffi::kk_dict_get(ctx(), self.raw, key.as_ptr(), 0, out) })
    }
    /// Page attributes such as /Resources may be stored in a parent node.
    pub fn get_inheritable(&self, key: &str) -> Option<Obj<'d>> {
        let key = cstring(key).ok()?;
        Self::fetch_optional(|out| unsafe { ffi::kk_dict_get(ctx(), self.raw, key.as_ptr(), 1, out) })
    }
    pub fn entries(&self) -> Vec<(String, Obj<'d>)> {
        let n = if self.is_dict() { self.len() } else { 0 };
        let mut result = Vec::with_capacity(n);
        for i in 0..n {
            let (mut key, mut value) = (std::ptr::null(), null_mut());
            if check(unsafe { ffi::kk_dict_entry(ctx(), self.raw, i as i32, &mut key, &mut value) }).is_ok() {
                let key = unsafe { CStr::from_ptr(key) }.to_string_lossy().into_owned();
                result.push((key, Obj { raw: value, _doc: PhantomData }));
            }
        }
        result
    }
    pub fn set(&self, key: &str, v: &Obj) -> Result<()> {
        let key = cstring(key)?;
        check(unsafe { ffi::kk_dict_put(ctx(), self.raw, key.as_ptr(), v.raw) })
    }
    pub fn remove(&self, key: &str) -> Result<()> {
        let key = cstring(key)?;
        check(unsafe { ffi::kk_dict_del(ctx(), self.raw, key.as_ptr()) })
    }

    /// Copy of an array or dictionary with everything inside it; only references lead to the same objects.
    pub fn copy(&self) -> Result<Obj<'d>> {
        match self.kind() {
            Kind::Array | Kind::Dict => Self::fetch(|out| unsafe { ffi::kk_copy(ctx(), self.raw, out) }),
            _ => Err(Error::new("only arrays and dictionaries can be copied")),
        }
    }

    // ---- streams ----

    /// Decoded stream contents.
    pub fn stream(&self) -> Result<Vec<u8>> {
        self.load_stream(0)
    }
    /// Stream contents as stored in the file, still compressed.
    pub fn raw_stream(&self) -> Result<Vec<u8>> {
        self.load_stream(1)
    }
    fn load_stream(&self, raw: i32) -> Result<Vec<u8>> {
        let mut b = ffi::kk_bytes::default();
        check(unsafe { ffi::kk_load_stream(ctx(), self.raw, raw, &mut b) })?;
        Ok(take_bytes(b))
    }

    /// Writes the decoded contents to a new file. Every part that is written shows up in `progress`.
    pub fn write_stream(&self, path: &Path, progress: &SaveProgress) -> Result<()> {
        check(unsafe { ffi::kk_write_stream(ctx(), self.raw, wide(path).as_ptr(), progress) })
    }

    /// PDF syntax of the object.
    pub fn print(&self) -> String {
        let mut b = ffi::kk_bytes::default();
        match check(unsafe { ffi::kk_obj_print(ctx(), self.raw, &mut b) }) {
            Ok(()) => String::from_utf8_lossy(&take_bytes(b)).into_owned(),
            Err(e) => format!("<{e}>"),
        }
    }
}
