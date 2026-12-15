//! Changes of the page list. Every function changes the document and the list of pages in the same way.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kokodoc_mupdf::{Document, Error, Obj, Result};

use crate::content::FontBook;
use crate::drafts::{OUTDATED, PictureEdit};
use crate::forms::{self, FieldValue};
use crate::pages::{PageEntry, PageId, PageKey};
use crate::readers::{Contents, Source};
use crate::session::Action;
use crate::{attachments, images};

/// A PDF or a picture that becomes part of the document.
#[derive(Clone, Debug)]
pub struct NewFile {
    pub path: PathBuf,
    pub password: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Insertion {
    pub files: Vec<NewFile>,
    /// The page that follows; `None` appends to the end.
    pub before: Option<PageId>,
}

pub(crate) enum Edit {
    Delete(Vec<PageId>),
    Move {
        pages: Vec<PageId>,
        before: Option<PageId>,
    },
    Rotate {
        pages: Vec<PageId>,
        quarters: i32,
    },
    Blank {
        before: Option<PageId>,
    },
    Files(Insertion),
    Picture(PageId, PictureEdit),
    /// Page, number of a form field (see [`crate::forms::Field::index`]) and its new contents.
    Fill(PageId, usize, FieldValue),
    Attach(Vec<PathBuf>),
    /// The key of an attached file.
    Detach(Vec<u8>),
    /// Fails in the middle.
    #[cfg(test)]
    Mistake,
}

impl Edit {
    pub fn action(&self) -> Action {
        match self {
            Self::Delete(_) => Action::DeletePages,
            Self::Move { .. } => Action::MovePages,
            Self::Rotate { .. } => Action::RotatePages,
            Self::Blank { .. } | Self::Files(_) => Action::InsertPages,
            Self::Picture(_, edit) => edit.action(),
            Self::Fill(..) => Action::FillForm,
            #[cfg(test)]
            Self::Mistake => Action::InsertPages,
            Self::Attach(_) => Action::AttachFiles,
            Self::Detach(_) => Action::DetachFile,
        }
    }
}

/// File number `file` of an insertion cannot be opened without the right password.
pub(crate) struct PasswordNeeded {
    pub file: usize,
    pub wrong: bool,
}

/// A PDF whose pages were inserted. Until the document is saved, they can also be read from there.
pub(crate) struct Added {
    pub source: Source,
    pub objects: usize,
    pub keys: Vec<PageKey>,
    pub ids: Vec<PageId>,
}

/// Size of a sheet when there is no other page to take it from: A4.
pub(crate) const A4: [f32; 2] = [595.276, 841.89];

/// Inserted files up to this size are read into memory. The contents of larger ones stay where they are until
/// the document is saved; meanwhile no other program can change them.
const READ_INTO_MEMORY: u64 = 32 << 20;

fn marks(entries: &[PageEntry], pages: &[PageId]) -> Vec<bool> {
    let pages: HashSet<PageId> = pages.iter().copied().collect();
    entries.iter().map(|e| pages.contains(&e.id)).collect()
}

/// Position in front of which something is inserted.
fn position(entries: &[PageEntry], before: Option<PageId>) -> usize {
    before.and_then(|id| entries.iter().position(|e| e.id == id)).unwrap_or(entries.len())
}

pub(crate) fn delete(doc: &Document, entries: &mut Vec<PageEntry>, pages: &[PageId]) -> Result<()> {
    let marked = marks(entries, pages);
    if marked.iter().all(|&m| m) {
        return Err(Error::new("at least one page has to remain"));
    }
    if marked.contains(&true) {
        doc.remove_pages(&marked)?;
        let mut marked = marked.iter();
        entries.retain(|_| !marked.next().unwrap());
    }
    Ok(())
}

pub(crate) fn move_pages(
    doc: &Document,
    entries: &mut Vec<PageEntry>,
    pages: &[PageId],
    before: Option<PageId>,
) -> Result<()> {
    let marked = marks(entries, pages);
    let at = position(entries, before);
    let pick = |range: std::ops::Range<usize>, wanted: bool| {
        range.filter(|&i| marked[i] == wanted).map(|i| entries[i]).collect::<Vec<_>>()
    };
    let moved = [pick(0..at, false), pick(0..entries.len(), true), pick(at..entries.len(), false)].concat();
    if moved.iter().zip(&*entries).any(|(a, b)| a.id != b.id) {
        doc.move_pages(&marked, at)?;
        *entries = moved;
    }
    Ok(())
}

/// Turns pages clockwise by quarters of a full turn.
pub(crate) fn rotate(doc: &Document, entries: &mut [PageEntry], pages: &[PageId], quarters: i32) -> Result<()> {
    if quarters.rem_euclid(4) == 0 {
        return Ok(());
    }
    let marked = marks(entries, pages);
    let indices: Vec<usize> = (0..entries.len()).filter(|&i| marked[i]).collect();
    // MuPDF looks for pages anew after every change: first find all of them, then change them.
    let found =
        indices.iter().map(|&i| Ok((doc.page_object(i)?, doc.page_info(i)?.rotate))).collect::<Result<Vec<_>>>()?;
    for (page, angle) in found {
        page.set("Rotate", &doc.new_int(i64::from((angle + quarters * 90).rem_euclid(360)))?)?;
    }
    for index in indices {
        entries[index].change(&doc.page_info(index)?);
    }
    Ok(())
}

/// Changes the contents of a form field, which can be visible on several pages.
pub(crate) fn fill(
    doc: &Document,
    fonts: &mut FontBook,
    entries: &mut [PageEntry],
    page: PageId,
    field: usize,
    value: &FieldValue,
) -> Result<()> {
    let page = entries.iter().position(|e| e.id == page).ok_or_else(|| Error::new(OUTDATED))?;
    for changed in forms::fill(doc, fonts, page, field, value)? {
        entries[changed].change(&doc.page_info(changed)?);
    }
    Ok(())
}

/// Visible size of the page next to a position.
fn neighbour(entries: &[PageEntry], at: usize) -> [f32; 2] {
    let page = at.checked_sub(1).and_then(|i| entries.get(i)).or(entries.get(at));
    page.map_or(A4, |e| [e.width, e.height])
}

/// Makes a page object without putting it into the document.
pub(crate) fn new_page<'d>(doc: &'d Document, [width, height]: [f32; 2], content: &str) -> Result<Obj<'d>> {
    let page = doc.new_dict()?;
    page.set("Type", &doc.new_name("Page")?)?;
    let media_box = doc.new_array()?;
    for v in [0.0, 0.0, width, height] {
        media_box.push(&doc.new_real(v)?)?;
    }
    page.set("MediaBox", &media_box)?;
    page.set("Resources", &doc.new_dict()?)?;
    if !content.is_empty() {
        page.set("Contents", &doc.add_stream(content.as_bytes(), None, false)?)?;
    }
    Ok(page)
}

fn insert_pages(doc: &Document, entries: &mut Vec<PageEntry>, at: usize, pages: &[Obj]) -> Result<()> {
    doc.insert_pages(at, pages)?;
    let new = doc.page_infos(at, pages.len())?;
    entries.splice(at..at, new.iter().map(PageEntry::new));
    Ok(())
}

pub(crate) fn insert_blank(doc: &Document, entries: &mut Vec<PageEntry>, before: Option<PageId>) -> Result<()> {
    let at = position(entries, before);
    let page = doc.add_object(&new_page(doc, neighbour(entries, at), "")?)?;
    insert_pages(doc, entries, at, &[page])
}

/// Inserts files one after the other. Stops at an encrypted file without the right password; then the caller
/// has to take back what was done.
pub(crate) fn insert_files(
    doc: &Document,
    entries: &mut Vec<PageEntry>,
    insertion: &Insertion,
    added: &mut Vec<Added>,
) -> Result<Option<PasswordNeeded>> {
    let mut at = position(entries, insertion.before);
    // Pictures in a row are inserted together.
    let mut pictures: Vec<Obj> = Vec::new();
    for (file, new) in insertion.files.iter().enumerate() {
        let sheet = neighbour(entries, at);
        let result: Result<()> = (|| {
            if !is_pdf(&new.path).map_err(cannot_open)? {
                let data = std::fs::read(&new.path).map_err(cannot_open)?;
                pictures.push(doc.add_object(&images::picture_page(doc, &data, sheet)?)?);
                return Ok(());
            }
            insert_pages(doc, entries, at, &pictures)?;
            at += pictures.len();
            pictures.clear();
            let pdf = insert_pdf(doc, entries, at, new)?;
            at += pdf.ids.len();
            added.push(pdf);
            Ok(())
        })();
        match result {
            Ok(()) => {}
            Err(e) if e.message == WRONG_PASSWORD => {
                return Ok(Some(PasswordNeeded { file, wrong: new.password.is_some() }));
            }
            Err(e) => {
                let name = new.path.file_name().unwrap_or_default().to_string_lossy();
                return Err(Error::new(format!("{name}: {}", e.message)));
            }
        }
    }
    insert_pages(doc, entries, at, &pictures)?;
    Ok(None)
}

/// What [`Source::open`] reports for encrypted files.
pub(crate) const WRONG_PASSWORD: &str = "wrong password";

fn cannot_open(e: std::io::Error) -> Error {
    Error::new(io_message("cannot open file", &e))
}

fn insert_pdf(doc: &Document, entries: &mut Vec<PageEntry>, at: usize, new: &NewFile) -> Result<Added> {
    let in_memory = std::fs::metadata(&new.path).map_err(cannot_open)?.len() <= READ_INTO_MEMORY;
    let contents = if in_memory {
        Contents::Memory(Arc::new(std::fs::read(&new.path).map_err(cannot_open)?))
    } else {
        Contents::File(new.path.clone())
    };
    let source = Source { contents, password: new.password.clone() };
    let from = source.open()?;
    let count = from.page_count()?;
    let base = if in_memory { None } else { doc.attach_file(&new.path, true)? };
    let title = new.path.file_stem().unwrap_or_default().to_string_lossy();
    doc.copy_pages(at, &from, base, &(0..count).collect::<Vec<_>>(), &title)?;
    attachments::copy_all(doc, &from)?;
    let pages: Vec<PageEntry> = doc.page_infos(at, count)?.iter().map(PageEntry::new).collect();
    let added = Added {
        source,
        objects: from.info()?.object_count,
        keys: pages.iter().map(|p| p.key).collect(),
        ids: pages.iter().map(|p| p.id).collect(),
    };
    entries.splice(at..at, pages);
    Ok(added)
}

/// Describes a Windows error in the form the interface can explain.
pub(crate) fn io_message(what: &str, e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(code) => format!("{what} (Windows error {code})"),
        None => format!("{what}: {e}"),
    }
}

/// PDF files have their signature within the first kilobyte; damaged ones are recognised by their name.
fn is_pdf(path: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut start = Vec::new();
    std::fs::File::open(path)?.take(1024).read_to_end(&mut start)?;
    let named_pdf = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    Ok(named_pdf || start.windows(5).any(|w| w == b"%PDF-"))
}
