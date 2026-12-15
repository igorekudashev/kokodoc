//! Printers of Windows: their list, their settings, and the paper to draw on.
//!
//! The only part of the engine that talks to the graphics functions of Windows. Everything here may take a
//! while (printers in the network answer slowly), so it must not be called from the interface thread.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use kokodoc_mupdf::{Error, Result};
use windows_sys::Win32::Foundation::{GetLastError, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DEVMODEW, DIB_RGB_COLORS, DM_COLLATE, DM_COPIES, DM_IN_BUFFER,
    DM_IN_PROMPT, DM_OUT_BUFFER, DeleteDC, GetDeviceCaps, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT,
    PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, RGBQUAD, SRCCOPY, StretchDIBits, VERTRES,
};
use windows_sys::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, OpenPrinterW, PRINTER_ENUM_CONNECTIONS,
    PRINTER_ENUM_LOCAL, PRINTER_HANDLE, PRINTER_INFO_4W,
};
use windows_sys::Win32::Storage::Xps::{
    AbortDoc, DC_COLLATE, DC_COPIES, DOCINFOW, DeviceCapabilitiesW, EndDoc, EndPage, StartDocW, StartPage,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn last_error(what: &str) -> Error {
    Error::new(format!("{what} (Windows error {})", unsafe { GetLastError() }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrinterList {
    pub names: Vec<String>,
    /// The one that Windows proposes.
    pub usual: Option<usize>,
}

/// All printers of this computer.
pub fn printers() -> PrinterList {
    let text = |p: *const u16| {
        let length = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, length) })
    };
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let (mut size, mut count) = (0, 0);
    unsafe { EnumPrintersW(flags, null(), 4, null_mut(), 0, &mut size, &mut count) };
    // The records contain pointers and want to be aligned.
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let filled =
        unsafe { EnumPrintersW(flags, null(), 4, buffer.as_mut_ptr().cast(), size, &mut size, &mut count) } != 0;
    let records = buffer.as_ptr().cast::<PRINTER_INFO_4W>();
    let mut names: Vec<String> =
        (0..if filled { count as usize } else { 0 }).map(|i| text(unsafe { (*records.add(i)).pPrinterName })).collect();
    names.sort_by_key(|n| n.to_lowercase());

    let (mut name, mut length) = ([0u16; 512], 512);
    let usual = unsafe { GetDefaultPrinterW(name.as_mut_ptr(), &mut length) } != 0;
    let usual = usual.then(|| text(name.as_ptr())).and_then(|usual| names.iter().position(|n| *n == usual));
    PrinterList { names, usual }
}

/// A printer with everything that can be chosen in its settings: paper, quality, both sides and so on.
#[derive(Clone)]
pub struct PrinterSetup {
    name: String,
    /// A `DEVMODEW` followed by data of the driver; the type makes sure that it is aligned.
    mode: Vec<u64>,
}

struct Handle(PRINTER_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { ClosePrinter(self.0) };
    }
}

impl PrinterSetup {
    /// The printer as it is set up in Windows.
    pub fn new(name: &str) -> Result<Self> {
        let mut setup = Self { name: name.to_owned(), mode: Vec::new() };
        setup.exchange(null_mut(), 0)?;
        Ok(setup)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Shows the settings window of the printer and waits for it. `owner` is the handle of the window it
    /// belongs to. Returns whether the user has agreed to the changes.
    pub fn change(&mut self, owner: isize) -> Result<bool> {
        self.exchange(owner as HWND, DM_IN_BUFFER | DM_IN_PROMPT)
    }

    /// Reads settings from the driver, starting from the present ones if `flags` say so.
    fn exchange(&mut self, owner: HWND, flags: u32) -> Result<bool> {
        let name = wide(&self.name);
        let mut handle = Handle(Default::default());
        if unsafe { OpenPrinterW(name.as_ptr(), &mut handle.0, null()) } == 0 {
            return Err(last_error("cannot open printer"));
        }
        let call = |out: *mut DEVMODEW, input: *const DEVMODEW, flags: u32| unsafe {
            DocumentPropertiesW(owner, handle.0, name.as_ptr(), out, input, flags)
        };
        let size = call(null_mut(), null(), 0);
        if size <= 0 {
            return Err(last_error("cannot read printer settings"));
        }
        let mut mode = vec![0u64; (size as usize).div_ceil(8)];
        let input = if self.mode.is_empty() { null() } else { self.mode() };
        match call(mode.as_mut_ptr().cast(), input, flags | DM_OUT_BUFFER) {
            1 => {
                self.mode = mode;
                Ok(true)
            }
            2 => Ok(false), // cancelled
            _ => Err(last_error("cannot read printer settings")),
        }
    }

    fn mode(&self) -> *const DEVMODEW {
        self.mode.as_ptr().cast()
    }

    /// Asks the printer to make the copies itself. Returns how often the pages have to be sent.
    pub(crate) fn set_copies(&mut self, copies: u32, collate: bool) -> u32 {
        let name = wide(&self.name);
        let ability = |what| unsafe { DeviceCapabilitiesW(name.as_ptr(), null(), what, null_mut(), self.mode()) };
        let able = ability(DC_COPIES) >= copies as i32 && (!collate || ability(DC_COLLATE) == 1);
        let mode = unsafe { &mut *self.mode.as_mut_ptr().cast::<DEVMODEW>() };
        mode.Anonymous1.Anonymous1.dmCopies = if able { copies as i16 } else { 1 };
        mode.dmCollate = i16::from(able && collate);
        mode.dmFields |= DM_COPIES | DM_COLLATE;
        if able { 1 } else { copies }
    }
}

/// Paper in dots of the printer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sheet {
    /// Dots per point.
    pub scale: [f32; 2],
    /// The part that can be printed on; drawing is relative to its upper left corner.
    pub area: [i32; 2],
    /// The whole sheet, and where the printable part begins on it.
    pub paper: [i32; 2],
    pub margin: [i32; 2],
}

/// A picture for the printer, without empty edges.
pub(crate) struct Patch {
    pub width: usize,
    pub height: usize,
    /// Rows from bottom to top, padded to four bytes; one byte per pixel (gray) or three (blue, green, red).
    pub data: Vec<u8>,
    pub is_gray: bool,
}

/// A document on its way to the printer. Dropping it before the end cancels it.
pub(crate) struct Printing {
    dc: HDC,
    is_open: bool,
}

impl Drop for Printing {
    fn drop(&mut self) {
        unsafe {
            if self.is_open {
                AbortDoc(self.dc);
            }
            DeleteDC(self.dc);
        }
    }
}

impl Printing {
    /// `output`: a file that gets what would go to the printer.
    pub fn start(setup: &PrinterSetup, title: &str, output: Option<&Path>) -> Result<Self> {
        let name = wide(&setup.name);
        let dc = unsafe { CreateDCW(null(), name.as_ptr(), null(), setup.mode()) };
        if dc.is_null() {
            return Err(last_error("cannot use printer"));
        }
        let mut printing = Self { dc, is_open: false };
        let title = wide(title);
        let output = output.map(|p| wide(&p.to_string_lossy()));
        let info = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: title.as_ptr(),
            lpszOutput: output.as_ref().map_or(null(), |o| o.as_ptr()),
            lpszDatatype: null(),
            fwType: 0,
        };
        if unsafe { StartDocW(dc, &info) } <= 0 {
            return Err(last_error("cannot start printing"));
        }
        printing.is_open = true;
        Ok(printing)
    }

    pub fn sheet(&self) -> Sheet {
        let ask = |what: u32| unsafe { GetDeviceCaps(self.dc, what as i32) };
        let area = [ask(HORZRES), ask(VERTRES)].map(|v| v.max(1));
        // Some programs that pretend to be printers know nothing about paper.
        let paper = [ask(PHYSICALWIDTH), ask(PHYSICALHEIGHT)];
        Sheet {
            scale: [ask(LOGPIXELSX), ask(LOGPIXELSY)].map(|v| v.max(1) as f32 / 72.0),
            area,
            paper: [paper[0].max(area[0]), paper[1].max(area[1])],
            margin: [ask(PHYSICALOFFSETX), ask(PHYSICALOFFSETY)],
        }
    }

    pub fn begin_page(&self) -> Result<()> {
        if unsafe { StartPage(self.dc) } <= 0 { Err(last_error("cannot print page")) } else { Ok(()) }
    }

    pub fn end_page(&self) -> Result<()> {
        if unsafe { EndPage(self.dc) } <= 0 { Err(last_error("cannot print page")) } else { Ok(()) }
    }

    /// Draws a picture at a place on the sheet; every pixel covers `zoom` dots in both directions.
    pub fn draw(&self, x: i32, y: i32, zoom: i32, patch: &Patch) -> Result<()> {
        #[repr(C)]
        struct Info {
            header: BITMAPINFOHEADER,
            colors: [RGBQUAD; 256],
        }
        let (width, height) = (patch.width as i32, patch.height as i32);
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: height,
            biPlanes: 1,
            biBitCount: if patch.is_gray { 8 } else { 24 },
            biCompression: BI_RGB,
            ..Default::default()
        };
        let gray = |v: usize| RGBQUAD { rgbBlue: v as u8, rgbGreen: v as u8, rgbRed: v as u8, rgbReserved: 0 };
        let info = Info { header, colors: std::array::from_fn(gray) };
        let drawn = unsafe {
            StretchDIBits(
                self.dc,
                x,
                y,
                width * zoom,
                height * zoom,
                0,
                0,
                width,
                height,
                patch.data.as_ptr().cast::<c_void>(),
                (&raw const info).cast::<BITMAPINFO>(),
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if drawn == 0 { Err(last_error("cannot print picture")) } else { Ok(()) }
    }

    pub fn finish(mut self) -> Result<()> {
        self.is_open = false;
        if unsafe { EndDoc(self.dc) } <= 0 { Err(last_error("cannot finish printing")) } else { Ok(()) }
    }
}
