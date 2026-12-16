//! File dialogs and files dropped onto the window.
//!
//! Windows' dialogs block, so every one runs on its own thread and leaves its result for the next frame.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{Context, Pos2, pos2};
use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::pages::{PageId, PageKey};
use kokodoc_engine::pdf::Point;
use kokodoc_engine::safety::Mutex;

/// What a file dialog is for. `tab` is the number of the document's session.
#[derive(Clone, Debug, PartialEq)]
pub enum Purpose {
    Open,
    /// Several files become one new document.
    Join,
    /// Pages in front of another one, or at the end.
    Insert {
        tab: u64,
        before: Option<PageId>,
    },
    SaveAs {
        tab: u64,
    },
    /// A picture for a page, in place of another one if its number is given.
    Picture {
        tab: u64,
        office: bool,
        page: PageId,
        /// Its middle, in points from the upper left corner of the page.
        at: Option<Point>,
        replace: Option<(PageKey, usize)>,
    },
    Extract {
        tab: u64,
        pages: Vec<PageId>,
    },
    Attach {
        tab: u64,
    },
    SaveFile {
        tab: u64,
        file: FileChoice,
    },
}

/// Finished dialogs: empty lists mean that the user changed their mind.
pub type Picked = (Purpose, Vec<PathBuf>);

#[derive(Clone)]
pub struct Dialogs {
    results: Arc<Mutex<Vec<Picked>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Dialogs belong to the window that requested them.
    template: rfd::FileDialog,
    pending: usize,
    /// Prepared answers for automatic tests, which cannot operate a dialog of Windows.
    answers: VecDeque<Vec<PathBuf>>,
}

/// Formats that can be inserted as pages, besides PDF.
pub const PICTURES: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "bmp", "gif", "tif", "tiff", "jp2", "jpx", "j2k", "jb2", "jbig2", "pbm", "pgm", "ppm",
];

pub fn is_picture(path: &Path) -> bool {
    path.extension().is_some_and(|e| PICTURES.iter().any(|p| e.eq_ignore_ascii_case(p)))
}

impl Dialogs {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { results: Arc::default(), wake, template: rfd::FileDialog::new(), answers: VecDeque::new(), pending: 0 }
    }

    pub fn set_owner(
        &mut self,
        window: &(impl raw_window_handle::HasWindowHandle + raw_window_handle::HasDisplayHandle),
    ) {
        self.template = rfd::FileDialog::new().set_parent(window);
    }

    pub fn pending(&self) -> bool {
        self.pending > 0
    }

    /// The next dialog answers with these files instead of appearing.
    pub fn prepare_answer(&mut self, files: Vec<PathBuf>) {
        self.answers.push_back(files);
    }

    pub fn take(&mut self) -> Vec<Picked> {
        let picked = std::mem::take(&mut *self.results.lock());
        self.pending -= picked.len();
        picked
    }

    /// Shows the dialog for a purpose. `suggestion` is the proposed name for files that will be written.
    pub fn ask(&mut self, purpose: Purpose, suggestion: Option<&Path>) {
        self.pending += 1;
        if let Some(files) = self.answers.pop_front() {
            self.results.lock().push((purpose, files));
            return (self.wake)();
        }
        let mut dialog = self.template.clone();
        if let Some(path) = suggestion {
            if let Some(folder) = path.parent().filter(|p| p.is_dir()) {
                dialog = dialog.set_directory(folder);
            }
            dialog = dialog.set_file_name(path.file_name().unwrap_or_default().to_string_lossy());
        }
        let diagram = suggestion.is_some_and(kokodoc_engine::vsdx::is_vsdx);
        let docx = suggestion.is_some_and(kokodoc_engine::docx::is_docx);
        let extension = if docx {
            "docx"
        } else if diagram {
            "vsdx"
        } else {
            "pdf"
        };
        let pdf: &[&str] = &["pdf"];
        let all: Vec<&str> = pdf.iter().chain(PICTURES).copied().collect();
        let dialog = match &purpose {
            Purpose::Open => dialog
                .set_title("Открыть документ")
                .add_filter("Документы PDF, Word и схемы Visio", &["pdf", "docx", "vsdx"])
                .add_filter("Документы Word", &["docx"])
                .add_filter("Документы PDF", pdf)
                .add_filter("Схемы Visio", &["vsdx"]),
            Purpose::Join => {
                dialog.set_title("Выберите файлы, которые станут одним документом").add_filter("PDF и картинки", &all)
            }
            Purpose::Insert { .. } => dialog
                .set_title("Вставить страницы из файлов")
                .add_filter("PDF и картинки", &all)
                .add_filter("Документы PDF", pdf)
                .add_filter("Картинки", PICTURES),
            Purpose::Picture { office: true, .. } => dialog
                .set_title("Выберите картинку")
                .add_filter("Картинки", &["png", "jpg", "jpeg", "bmp", "gif", "webp", "tiff", "tif"]),
            Purpose::Picture { .. } => dialog.set_title("Выберите картинку").add_filter("Картинки", PICTURES),
            Purpose::SaveAs { .. } if docx => dialog.set_title("Сохранить как").add_filter("Документ Word", &["docx"]),
            Purpose::SaveAs { .. } if diagram => dialog.set_title("Сохранить как").add_filter("Схема Visio", &["vsdx"]),
            Purpose::SaveAs { .. } => dialog.set_title("Сохранить как").add_filter("Документ PDF", pdf),
            Purpose::Extract { .. } => {
                dialog.set_title("Сохранить выбранные страницы в новый файл").add_filter("Документ PDF", pdf)
            }
            Purpose::Attach { .. } => dialog.set_title("Прикрепить файлы к документу"),
            Purpose::SaveFile { .. } => dialog.set_title("Сохранить прикреплённый файл"),
        };
        let (results, wake) = (self.results.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let files = match purpose {
                Purpose::SaveAs { .. } | Purpose::Extract { .. } => {
                    dialog.save_file().map(|p| with_extension(p, extension)).into_iter().collect()
                }
                Purpose::SaveFile { .. } => dialog.save_file().into_iter().collect(),
                Purpose::Picture { .. } => dialog.pick_file().into_iter().collect(),
                _ => dialog.pick_files().unwrap_or_default(),
            };
            results.lock().push((purpose, files));
            wake();
        });
    }
}

fn with_extension(path: PathBuf, extension: &str) -> PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)) {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(extension);
    name.into()
}

/// Sorts files the way Explorer does: "page 2" comes before "page 10".
pub fn sort_by_name(files: &mut [PathBuf]) {
    let name = |p: &PathBuf| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    files.sort_by(|a, b| compare(&name(a), &name(b)));
}

fn compare(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |chars: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(d) = chars.next_if(char::is_ascii_digit) {
                        digits.push(d);
                    }
                    let digits = digits.trim_start_matches('0').to_owned();
                    (digits.len(), digits)
                };
                let order = number(&mut a).cmp(&number(&mut b));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (x, y) => {
                if x != y {
                    return x.cmp(&y);
                }
                if x.is_none() {
                    return Ordering::Equal;
                }
                a.next();
                b.next();
            }
        }
    }
}

/// Where the pointer is while files are dragged over the window: Windows sends no mouse events then.
pub fn drag_position(ctx: &Context) -> Option<Pos2> {
    let Some(window) = ctx.input(|i| i.viewport().inner_rect) else {
        return ctx.pointer_latest_pos(); // automatic tests
    };
    Some(cursor_position()? / ctx.pixels_per_point() - window.min.to_vec2())
}

pub(crate) fn cursor_position() -> Option<Pos2> {
    let mut point = windows_sys::Win32::Foundation::POINT::default();
    let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) };
    (ok != 0).then(|| pos2(point.x as f32, point.y as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_sorted_like_in_explorer() {
        let mut files: Vec<PathBuf> =
            ["стр 10.jpg", "стр 2.jpg", "Стр 1.jpg", "стр 02b.jpg", "a.pdf"].map(Into::into).into();
        sort_by_name(&mut files);
        let names: Vec<_> = files.iter().map(|f| f.to_str().unwrap()).collect();
        assert_eq!(names, ["a.pdf", "Стр 1.jpg", "стр 2.jpg", "стр 02b.jpg", "стр 10.jpg"]);
    }

    #[test]
    fn save_dialog_keeps_document_extension() {
        assert_eq!(with_extension("отчёт 1.2".into(), "pdf"), Path::new("отчёт 1.2.pdf"));
        assert_eq!(with_extension("A.DOCX".into(), "docx"), Path::new("A.DOCX"));
        assert_eq!(with_extension("книга".into(), "docx"), Path::new("книга.docx"));
        assert_eq!(with_extension("A.VSDX".into(), "vsdx"), Path::new("A.VSDX"));
        assert_eq!(with_extension("А".into(), "vsdx"), Path::new("А.vsdx"));
        assert_eq!(with_extension("A.PDF".into(), "pdf"), Path::new("A.PDF"));
    }
}
