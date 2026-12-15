//! Files attached to a document: the list that the document keeps, and paper clips on pages.
//!
//! The list is a tree of names in /Names /EmbeddedFiles of the catalogue. It is read completely and written
//! back as a single node: documents have a handful of files, not thousands.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kokodoc_mupdf::{Document, Error, Matrix, Obj, Rect, Result};

use crate::edits::io_message;
use crate::pages::PageId;

/// A file inside the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// Names the file in commands: its key in the document's list.
    pub key: Vec<u8>,
    pub name: String,
    pub description: String,
    pub size: Option<u64>,
}

/// A paper clip on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFile {
    /// Position among the annotations of the page.
    pub index: usize,
    /// In points from the upper left corner of the page.
    pub rect: Rect,
    pub name: String,
}

/// Attached files are kept in memory until the document is saved.
const MAX_SIZE: u64 = 1 << 30;

/// Entries of the list: key and file specification.
fn entries(doc: &Document) -> Result<Vec<(Vec<u8>, Obj<'_>)>> {
    fn walk<'d>(node: &Obj<'d>, depth: usize, found: &mut Vec<(Vec<u8>, Obj<'d>)>) {
        if depth > 32 || found.len() > 100_000 {
            return;
        }
        for pair in node.get("Names").map(|n| n.items()).unwrap_or_default().chunks(2) {
            if let [key, file] = pair
                && let Some(key) = key.as_bytes()
            {
                found.push((key, file.clone()));
            }
        }
        for kid in node.get("Kids").map(|k| k.items()).unwrap_or_default() {
            walk(&kid, depth + 1, found);
        }
    }
    let mut found = Vec::new();
    let names = doc.trailer()?.get("Root").and_then(|r| r.get("Names"));
    if let Some(files) = names.and_then(|n| n.get("EmbeddedFiles")) {
        walk(&files, 0, &mut found);
    }
    Ok(found)
}

/// Replaces the list. Must run inside an operation.
fn write_entries(doc: &Document, mut entries: Vec<(Vec<u8>, Obj)>) -> Result<()> {
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let root = doc.trailer()?.get("Root").ok_or_else(|| Error::new("the document has no catalogue"))?;
    let names = match root.get("Names").filter(Obj::is_dict) {
        Some(names) => names,
        None => {
            root.set("Names", &doc.new_dict()?)?;
            root.get("Names").ok_or_else(|| Error::new("cannot add a list of files"))?
        }
    };
    if entries.is_empty() {
        return names.remove("EmbeddedFiles");
    }
    let list = doc.new_array()?;
    for (key, file) in entries {
        list.push(&doc.new_string(&key)?)?;
        // An object written in place must not become part of two lists.
        if file.number().is_some() { list.push(&file)? } else { list.push(&doc.add_object(&file.copy()?)?)? }
    }
    let node = doc.new_dict()?;
    node.set("Names", &list)?;
    names.set("EmbeddedFiles", &doc.add_object(&node)?)
}

fn name_of(file: &Obj) -> Option<String> {
    // The keys for single systems are from the last century.
    let name = ["UF", "F", "Unix", "DOS", "Mac"].iter().find_map(|k| file.get(k)?.as_text())?;
    // Only the last part of a path, and nothing that Windows would not accept as a name.
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    Some(name.trim().to_owned()).filter(|n| !n.is_empty())
}

fn contents_of<'d>(file: &Obj<'d>) -> Option<Obj<'d>> {
    let versions = file.get("EF")?;
    ["UF", "F", "Unix", "DOS", "Mac"].iter().find_map(|k| versions.get(k).filter(Obj::is_stream))
}

fn size_of(file: &Obj) -> Option<u64> {
    contents_of(file)?.get("Params")?.get("Size")?.as_int()?.try_into().ok()
}

/// Files in the list of the document.
pub(crate) fn list(doc: &Document) -> Vec<Attachment> {
    let describe = |(key, file): (Vec<u8>, Obj)| {
        contents_of(&file)?;
        Some(Attachment {
            name: name_of(&file).unwrap_or_else(|| String::from_utf8_lossy(&key).into_owned()),
            description: file.get("Desc").and_then(|d| d.as_text()).unwrap_or_default(),
            size: size_of(&file),
            key,
        })
    };
    entries(doc).unwrap_or_default().into_iter().filter_map(describe).collect()
}

/// Files attached to places on a page.
pub(crate) fn on_page(page: &Obj, to_view: &Matrix) -> Vec<PageFile> {
    let Some(notes) = page.get("Annots") else { return Vec::new() };
    let describe = |index: usize| {
        let note = notes.at(index)?;
        if !note.get("Subtype")?.is_name("FileAttachment") {
            return None;
        }
        let file = note.get("FS")?;
        contents_of(&file)?;
        Some(PageFile {
            index,
            rect: to_view.apply_rect(&note.get("Rect")?.as_rect()?),
            name: name_of(&file).unwrap_or_else(|| "file".into()),
        })
    };
    (0..notes.len()).filter_map(describe).collect()
}

/// Which file a command is about.
#[derive(Clone, Debug, PartialEq)]
pub enum FileChoice {
    /// See [`Attachment::key`].
    Listed(Vec<u8>),
    /// A page and [`PageFile::index`].
    OnPage(PageId, usize),
}

/// Contents of a listed file.
pub(crate) fn listed<'d>(doc: &'d Document, key: &[u8]) -> Result<Obj<'d>> {
    let found = entries(doc)?.into_iter().find(|(k, _)| k == key);
    found.and_then(|(_, file)| contents_of(&file)).ok_or_else(missing)
}

/// Contents of a file on a page.
pub(crate) fn pinned<'d>(page: &Obj<'d>, index: usize) -> Result<Obj<'d>> {
    page.get("Annots").and_then(|a| contents_of(&a.at(index)?.get("FS")?)).ok_or_else(missing)
}

fn missing() -> Error {
    Error::new("the attached file is missing")
}

/// A file on its way into a document.
struct NewFile {
    name: String,
    description: String,
    data: Vec<u8>,
    /// In the form of PDF.
    modified: Option<Vec<u8>>,
}

impl NewFile {
    fn read(path: &Path) -> Result<Self> {
        let cannot_open = |e: std::io::Error| Error::new(io_message("cannot open file", &e));
        let info = std::fs::metadata(path).map_err(cannot_open)?;
        if info.len() > MAX_SIZE {
            return Err(Error::new("the file is too large to be attached"));
        }
        Ok(Self {
            name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            description: String::new(),
            data: std::fs::read(path).map_err(cannot_open)?,
            modified: info.modified().ok().map(|time| date(time).into_bytes()),
        })
    }

    /// Makes the object that describes the file.
    fn write<'d>(&self, doc: &'d Document) -> Result<Obj<'d>> {
        let params = doc.new_dict()?;
        params.set("Size", &doc.new_int(self.data.len() as i64)?)?;
        if let Some(date) = &self.modified {
            params.set("ModDate", &doc.new_string(date)?)?;
        }
        let dict = doc.new_dict()?;
        dict.set("Type", &doc.new_name("EmbeddedFile")?)?;
        dict.set("Params", &params)?;
        let contents = doc.add_stream(&self.data, Some(&dict), false)?;
        let versions = doc.new_dict()?;
        versions.set("F", &contents)?;
        versions.set("UF", &contents)?;
        let file = doc.new_dict()?;
        file.set("Type", &doc.new_name("Filespec")?)?;
        file.set("F", &doc.new_text(&self.name)?)?;
        file.set("UF", &doc.new_text(&self.name)?)?;
        if !self.description.is_empty() {
            file.set("Desc", &doc.new_text(&self.description)?)?;
        }
        file.set("EF", &versions)?;
        doc.add_object(&file)
    }
}

/// Adds a file to the list. Keys are unique; what the reader sees is the name inside the description.
fn add<'d>(doc: &'d Document, all: &mut Vec<(Vec<u8>, Obj<'d>)>, file: &NewFile) -> Result<()> {
    let name = &file.name;
    let key = (1..)
        .map(|n| if n == 1 { name.clone() } else { format!("{name} ({n})") })
        .find_map(|key| {
            let key = doc.new_text(&key).ok()?.as_bytes()?;
            all.iter().all(|(k, _)| *k != key).then_some(key)
        })
        .expect("there is always a free key");
    all.push((key, file.write(doc)?));
    Ok(())
}

pub(crate) fn attach(doc: &Document, files: &[PathBuf]) -> Result<()> {
    let mut all = entries(doc)?;
    for path in files {
        NewFile::read(path).and_then(|file| add(doc, &mut all, &file)).map_err(|e| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            Error::new(format!("{name}: {}", e.message))
        })?;
    }
    write_entries(doc, all)
}

/// Takes over the files of another document whose pages are inserted.
pub(crate) fn copy_all(doc: &Document, from: &Document) -> Result<()> {
    let found = entries(from)?;
    if found.is_empty() {
        return Ok(());
    }
    let mut all = entries(doc)?;
    for (key, file) in found {
        let Some(contents) = contents_of(&file).filter(|_| size_of(&file).is_none_or(|s| s <= MAX_SIZE)) else {
            continue;
        };
        // A damaged attachment is no reason to refuse the pages.
        let Ok(data) = contents.stream() else { continue };
        let copy = NewFile {
            name: name_of(&file).unwrap_or_else(|| String::from_utf8_lossy(&key).into_owned()),
            description: file.get("Desc").and_then(|d| d.as_text()).unwrap_or_default(),
            data,
            modified: contents.get("Params").and_then(|p| p.get("ModDate")?.as_bytes()),
        };
        add(doc, &mut all, &copy)?;
    }
    write_entries(doc, all)
}

pub(crate) fn detach(doc: &Document, key: &[u8]) -> Result<()> {
    let mut all = entries(doc)?;
    let count = all.len();
    all.retain(|(k, _)| k != key);
    if all.len() == count { Err(missing()) } else { write_entries(doc, all) }
}

/// A moment in the form of PDF: D:20261215173000Z.
fn date(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = ((seconds / 86_400) as i64, seconds % 86_400);
    // Days of the civil calendar, counted from 1 March of year 0.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let m = (5 * day_of_year + 2) / 153;
    let (day, month) = (day_of_year - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("D:{year:04}{month:02}{day:02}{:02}{:02}{:02}Z", rest / 3600, rest / 60 % 60, rest % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn dates_are_written_like_pdf_wants() {
        let at = |seconds: u64| date(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "D:19700101000000Z");
        assert_eq!(at(951_782_400), "D:20000229000000Z");
        assert_eq!(at(1_797_355_800), "D:20261215173000Z");
    }
}
