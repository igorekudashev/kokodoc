//! Printing: pages are drawn at the resolution of the printer and sent to it in strips.
//!
//! A job works with its own copy of the document, so the user can go on editing. Strips are drawn by several
//! threads; only one of them talks to the printer.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;

use kokodoc_mupdf::{DisplayList, Document, Error, LIST_ANNOTS, LIST_WIDGETS, Matrix, Result, SaveProgress};

use crate::actor::Actor;
use crate::pages::PageId;
use crate::printer::{Patch, PrinterSetup, Printing, Sheet};
use crate::render::PageWeight;
use crate::safety::guarded;
use crate::session::{Action, Notice, Shared};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scaling {
    /// Pages that are too large for the paper are made smaller.
    #[default]
    Shrink,
    /// Every page fills the paper.
    Fit,
    /// Original size; what does not fit is cut off.
    Actual,
}

#[derive(Clone)]
pub struct PrintJob {
    pub printer: String,
    /// Settings other than the usual ones.
    pub setup: Option<PrinterSetup>,
    pub pages: Vec<PageId>,
    pub copies: u32,
    /// Copies come as complete sets.
    pub collate: bool,
    pub scaling: Scaling,
    /// A file that gets what would go to the printer.
    pub output: Option<PathBuf>,
}

/// State of a running job, shared between threads.
#[derive(Debug, Default)]
pub struct PrintProgress {
    done: AtomicUsize,
    total: AtomicUsize,
    is_cancelled: AtomicBool,
}

impl PrintProgress {
    /// Pages that are finished, and all of them.
    pub fn pages(&self) -> (usize, usize) {
        (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }

    pub fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
    }

    fn check(&self) -> Result<()> {
        if self.is_cancelled.load(Ordering::Relaxed) { Err(Error::new(CANCELLED)) } else { Ok(()) }
    }
}

const CANCELLED: &str = "printing was cancelled";

/// Higher resolutions than this do not make pages better, only slower.
const ENOUGH: f32 = 600.0 / 72.0;
/// Pixels drawn in one piece.
const STRIP: usize = 3 << 20;

/// Where a page goes on the paper.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// View space -> dots, relative to the upper left corner of the page on paper.
    matrix: Matrix,
    /// This corner relative to the printable area.
    x: i32,
    y: i32,
    /// Size on paper in dots.
    width: i32,
    height: i32,
}

/// Puts a page (size in points) on a sheet. Wide pages are turned on tall paper and the other way round.
fn place([width, height]: [f32; 2], sheet: &Sheet, scaling: Scaling) -> Place {
    let [sx, sy] = sheet.scale;
    let area = [sheet.area[0] as f32 / sx, sheet.area[1] as f32 / sy];
    let turned = (width > height) != (area[0] > area[1]) && width != height;
    let (w, h) = if turned { (height, width) } else { (width, height) };
    let fit = (area[0] / w).min(area[1] / h);
    let zoom = match scaling {
        Scaling::Shrink => fit.min(1.0),
        Scaling::Fit => fit,
        Scaling::Actual => 1.0,
    };
    let (zx, zy) = (zoom * sx, zoom * sy);
    let size = [w * zx, h * zy];
    let matrix =
        if turned { Matrix::new(0.0, zy, -zx, 0.0, size[0], 0.0) } else { Matrix::new(zx, 0.0, 0.0, zy, 0.0, 0.0) };
    // In its original size a page has the same margins as on the screen; otherwise it uses the printable area.
    let corner = |i: usize| {
        let middle =
            if zoom == 1.0 { sheet.paper[i] as f32 / 2.0 - sheet.margin[i] as f32 } else { sheet.area[i] as f32 / 2.0 };
        (middle - size[i] / 2.0).round() as i32
    };
    Place { matrix, x: corner(0), y: corner(1), width: size[0].ceil() as i32, height: size[1].ceil() as i32 }
}

/// Cuts away white edges and leaves out colours where there are none. The result comes with the position of
/// its upper left corner; there is none for an empty picture.
fn patch(rgba: &[u8], width: usize, height: usize) -> Option<(usize, usize, Patch)> {
    let pixels = rgba.as_chunks::<4>().0;
    let is_white = |p: &[u8; 4]| p[..3] == [255; 3];
    let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
    let mut is_gray = true;
    for (y, row) in pixels.chunks_exact(width).enumerate() {
        let Some(first) = row.iter().position(|p| !is_white(p)) else { continue };
        let last = row.iter().rposition(|p| !is_white(p)).unwrap_or(first);
        (left, right) = (left.min(first), right.max(last + 1));
        (top, bottom) = (top.min(y), y + 1);
        is_gray = is_gray && row[first..=last].iter().all(|p| p[0] == p[1] && p[1] == p[2]);
    }
    if bottom == 0 {
        return None;
    }
    let (w, h) = (right - left, bottom - top);
    let stride = (w * if is_gray { 1 } else { 3 }).next_multiple_of(4);
    let mut data = vec![0u8; stride * h];
    for (row, out) in (top..bottom).rev().zip(data.chunks_exact_mut(stride)) {
        let pixels = pixels[row * width + left..row * width + right].iter();
        if is_gray {
            pixels.zip(out).for_each(|(p, o)| *o = p[0]);
        } else {
            pixels.zip(out.as_chunks_mut::<3>().0).for_each(|(p, o)| *o = [p[2], p[1], p[0]]);
        }
    }
    Some((left, top, Patch { width: w, height: h, data, is_gray }))
}

/// Draws a page and sends it to the printer strip by strip.
fn print_page(
    printing: &Printing,
    list: &DisplayList,
    size: [f32; 2],
    scaling: Scaling,
    progress: &PrintProgress,
) -> Result<()> {
    let sheet = printing.sheet();
    let place = place(size, &sheet, scaling);
    let coarse = (sheet.scale[0].min(sheet.scale[1]) / ENOUGH).floor().max(1.0);
    let matrix = place.matrix.then(&Matrix::scale(1.0 / coarse, 1.0 / coarse));
    let coarse = coarse as i32;
    // The part of the page on the paper, in pixels of the picture.
    let span = |start: i32, length: i32, room: i32| {
        ((-start).max(0) / coarse, (length.min(room - start).max(0) as usize).div_ceil(coarse as usize) as i32)
    };
    let (x0, x1) = span(place.x, place.width, sheet.area[0]);
    let (y0, y1) = span(place.y, place.height, sheet.area[1]);
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let (width, height) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let rows = (STRIP / width).clamp(16, 2048);
    let count = height.div_ceil(rows);
    let draw = |number: usize| -> Result<Option<(usize, usize, Patch)>> {
        let top = number * rows;
        let h = rows.min(height - top);
        let mut rgba = vec![0u8; width * h * 4];
        list.render(&matrix, x0, y0 + top as i32, width, h, &mut rgba, None)?;
        Ok(patch(&rgba, width, h).map(|(x, y, patch)| (x, top + y, patch)))
    };
    let send = |drawn: Option<(usize, usize, Patch)>| match drawn {
        Some((x, y, patch)) => {
            let at = |offset: i32, first: i32, pixel: usize| offset + (first + pixel as i32) * coarse;
            printing.draw(at(place.x, x0, x), at(place.y, y0, y), coarse, &patch)
        }
        None => Ok(()),
    };

    // A large picture is decoded once, for the first strip; the others find it ready.
    let alone = if PageWeight::of(list.stats()) == PageWeight::Images { 1 } else { 0 };
    for number in 0..alone {
        send(draw(number)?)?;
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(1, 12);
    let next = AtomicUsize::new(alone);
    std::thread::scope(|scope| {
        let (results, finished) = sync_channel(threads);
        for _ in 0..threads.min(count) {
            let (results, next, draw) = (results.clone(), &next, &draw);
            scope.spawn(move || {
                loop {
                    let number = next.fetch_add(1, Ordering::Relaxed);
                    if number >= count || progress.check().is_err() || results.send((number, draw(number))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(results);
        let (mut ready, mut expected) = (BTreeMap::new(), alone);
        // Leaving early drops the receiver, and the threads stop.
        for (number, drawn) in finished {
            progress.check()?;
            ready.insert(number, drawn?);
            while let Some(drawn) = ready.remove(&expected) {
                send(drawn)?;
                expected += 1;
            }
        }
        progress.check()
    })
}

/// Prints pages of a document.
fn run(doc: &Document, pages: &[usize], title: &str, job: PrintJob, progress: &PrintProgress) -> Result<()> {
    print_lists(pages, title, job, progress, |index| {
        let info = doc.page_info(index)?;
        let list = doc.page_list(index, LIST_ANNOTS | LIST_WIDGETS, None)?;
        Ok((list, [info.width, info.height]))
    })
}

pub(crate) fn print_lists(
    pages: &[usize],
    title: &str,
    job: PrintJob,
    progress: &PrintProgress,
    list: impl Fn(usize) -> Result<(DisplayList, [f32; 2])>,
) -> Result<()> {
    let mut setup = match job.setup {
        Some(setup) => setup,
        None => PrinterSetup::new(&job.printer)?,
    };
    let repeat = setup.set_copies(job.copies.max(1), job.collate) as usize;
    let order: Vec<usize> = if job.collate {
        (0..repeat).flat_map(|_| pages).copied().collect()
    } else {
        pages.iter().flat_map(|&p| std::iter::repeat_n(p, repeat)).collect()
    };
    progress.total.store(order.len(), Ordering::Relaxed);
    let printing = Printing::start(&setup, title, job.output.as_deref())?;
    for index in order {
        progress.check()?;
        let (list, size) = list(index)?;
        printing.begin_page()?;
        print_page(&printing, &list, size, job.scaling, progress)?;
        printing.end_page()?;
        progress.done.fetch_add(1, Ordering::Relaxed);
    }
    printing.finish()
}

/// Print immutable page snapshots on a separate thread for both Office formats.
pub(crate) fn print_snapshot(
    shared: &Arc<Shared>,
    table: &crate::pages::PageTable,
    path: &std::path::Path,
    job: PrintJob,
    list: impl Fn(usize) -> Result<(DisplayList, [f32; 2])> + Send + 'static,
) {
    let wanted: std::collections::HashSet<_> = job.pages.iter().copied().collect();
    let pages: Vec<_> =
        table.entries.iter().enumerate().filter_map(|(i, e)| wanted.contains(&e.id).then_some(i)).collect();
    let progress = Arc::new(PrintProgress::default());
    progress.total.store(pages.len(), Ordering::Relaxed);
    let title = path.file_name().unwrap_or_default().to_string_lossy().to_string();
    let shared = shared.clone();
    shared.update(|s| s.printing = Some(progress.clone()));
    std::thread::spawn(move || {
        let result = guarded(|| print_lists(&pages, &title, job, &progress, list));
        shared.update(|s| s.printing = None);
        match result {
            Ok(()) => shared.notify(Notice::Printed(pages.len())),
            Err(e) if e.message == CANCELLED || e.message.ends_with(DECLINED) => {}
            Err(e) => shared.notify(Notice::Failed(Action::Print, e.message)),
        }
    });
}

/// Error number of Windows for a dialog that was closed without an answer, such as the one of "Microsoft Print
/// to PDF" that asks for a file name.
const DECLINED: &str = "(Windows error 1223)";

impl Actor {
    /// Prints in the background.
    pub(crate) fn print(&mut self, job: PrintJob) {
        let wanted: std::collections::HashSet<PageId> = job.pages.iter().copied().collect();
        let entries = self.pages.entries.iter().enumerate();
        let pages: Vec<usize> = entries.filter(|(_, e)| wanted.contains(&e.id)).map(|(i, _)| i).collect();
        let near = std::env::temp_dir().join("kokodoc-print");
        let copy = match self.snapshot(&near, &SaveProgress::default()) {
            Ok(copy) => copy,
            Err(e) => return self.fail(Action::Print, e),
        };
        let progress = Arc::new(PrintProgress::default());
        progress.total.store(pages.len(), Ordering::Relaxed);
        self.shared.update(|s| s.printing = Some(progress.clone()));
        let name = self.path.as_deref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        let title = name.unwrap_or_else(|| "kokodoc".into());
        let shared = self.shared.clone();
        let work = move || {
            let result = guarded(|| run(copy.document(), &pages, &title, job, &progress));
            shared.update(|s| s.printing = None);
            match result {
                Ok(()) => shared.notify(Notice::Printed(pages.len())),
                Err(e) if e.message == CANCELLED || e.message.ends_with(DECLINED) => {}
                Err(e) => shared.notify(Notice::Failed(Action::Print, e.message)),
            }
        };
        let thread = std::thread::Builder::new().name("print".into()).stack_size(16 << 20);
        thread.spawn(work).expect("cannot start a thread");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A4 at 100 dots per inch with margins of 20 dots.
    const SHEET: Sheet = Sheet { scale: [100.0 / 72.0; 2], area: [787, 1129], paper: [827, 1169], margin: [20, 20] };

    #[test]
    fn pages_are_placed_on_paper() {
        let a4 = [595.0, 842.0];
        let actual = place(a4, &SHEET, Scaling::Actual);
        assert_eq!((actual.x, actual.y, actual.width, actual.height), (-20, -20, 827, 1170));
        let shrunk = place(a4, &SHEET, Scaling::Shrink);
        assert!(shrunk.width <= 788 && shrunk.height == 1114 && shrunk.x == 0 && shrunk.y == 8, "{shrunk:?}");

        // A small page keeps its size unless it has to fill the paper.
        let small = place([100.0, 200.0], &SHEET, Scaling::Shrink);
        assert_eq!((small.width, small.height, small.x), (139, 278, 324));
        assert_eq!(place([100.0, 200.0], &SHEET, Scaling::Fit).height, 1129);

        // A wide page is turned: its upper edge is on the right side of the paper.
        let wide = place([842.0, 595.0], &SHEET, Scaling::Shrink);
        assert_eq!((wide.width, wide.height), (shrunk.width, shrunk.height));
        let corner = wide.matrix.apply(kokodoc_mupdf::Point::new(842.0, 0.0));
        assert!((corner.x - wide.width as f32).abs() < 1.0 && (corner.y - wide.height as f32).abs() < 1.0);
    }

    #[test]
    fn white_edges_and_missing_colours_are_left_out() {
        let mut rgba = vec![255u8; 8 * 6 * 4];
        assert!(patch(&rgba, 8, 6).is_none());
        let mut set = |x: usize, y: usize, color: [u8; 3]| rgba[(y * 8 + x) * 4..][..3].copy_from_slice(&color);
        set(2, 1, [10, 10, 10]);
        set(6, 4, [0, 0, 0]);
        let (x, y, gray) = patch(&rgba, 8, 6).unwrap();
        assert_eq!((x, y, gray.width, gray.height, gray.is_gray), (2, 1, 5, 4, true));
        assert_eq!((gray.data.len(), gray.data[3 * 8], gray.data[4]), (4 * 8, 10, 0), "the last row comes first");
        rgba[(8 + 2) * 4] = 200;
        let (_, _, colored) = patch(&rgba, 8, 6).unwrap();
        assert_eq!((colored.is_gray, colored.data.len()), (false, 4 * 16));
        assert_eq!(colored.data[3 * 16..][..3], [10, 10, 200]);
    }
}
