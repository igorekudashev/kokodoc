//! Open Packaging Conventions. Never extract an entry to a path supplied by a document.
use super::{Scene, read, text::Fonts, write};
use crate::{edits::io_message, save::TempFile};
use kokodoc_mupdf::{Error, Result, SaveProgress};
use roxmltree::{Document, Node};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Write},
    path::Path,
    sync::{Arc, atomic::Ordering},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) fn invalid() -> Error {
    Error::new("invalid Visio diagram")
}
pub(super) fn xml(s: &str) -> Result<Document<'_>> {
    Document::parse(s).map_err(|_| invalid())
}
pub(super) fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.has_tag_name(name))
}
pub(super) fn id(n: Node<'_, '_>) -> Option<u32> {
    n.attribute("ID")?.parse().ok()
}
pub(super) fn rel<'a>(n: Node<'a, 'a>) -> Option<&'a str> {
    child(n, "Rel")?.attributes().find(|a| a.name() == "id").map(|a| a.value())
}
pub(super) fn rels_path(path: &str) -> String {
    let (parent, file) = path.rsplit_once('/').unwrap_or(("", path));
    if parent.is_empty() { format!("_rels/{file}.rels") } else { format!("{parent}/_rels/{file}.rels") }
}
fn target(base: &str, link: &str) -> Option<String> {
    let mut parts: Vec<&str> = if link.starts_with('/') { vec![] } else { base.split('/').collect() };
    parts.pop();
    for p in link.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(p),
        }
    }
    Some(parts.join("/"))
}
type Rels = HashMap<String, String>;
pub(super) struct Sheet {
    pub path: String,
    pub original: Arc<Scene>,
}
trait ArchiveReader: Read + std::io::Seek + Send {}
impl<T: Read + std::io::Seek + Send> ArchiveReader for T {}

pub(super) struct Package {
    archive: ZipArchive<Box<dyn ArchiveReader>>,
    pub sheets: Vec<Sheet>,
    pub signed: bool,
    pub length: u64,
    pub highest_id: u32,
    remaining: u64,
}
impl Package {
    pub fn open(path: &Path, fonts: &mut Fonts) -> Result<Self> {
        let file = File::open(path).map_err(|e| Error::new(io_message("cannot open file", &e)))?;
        let length = file.metadata().map_or(0, |m| m.len());
        // A later Save As may still need original ZIP entries even if the source is
        // edited by another application. Large inputs stay on disk, shared read/delete.
        let input: Box<dyn ArchiveReader> = if length <= 32 << 20 {
            let mut bytes = Vec::with_capacity(length as usize);
            file.take(length).read_to_end(&mut bytes).map_err(|_| invalid())?;
            Box::new(std::io::Cursor::new(bytes))
        } else {
            use std::os::windows::fs::OpenOptionsExt;
            Box::new(
                File::options()
                    .read(true)
                    .share_mode(1 | 4)
                    .open(path)
                    .map_err(|e| Error::new(io_message("cannot open file", &e)))?,
            )
        };
        let archive = ZipArchive::new(input).map_err(|_| invalid())?;
        let signed = archive.file_names().any(|name| name.starts_with("_xmlsignatures/"));
        let mut package = Self { archive, sheets: Vec::new(), signed, length, highest_id: 0, remaining: 512 << 20 };
        package.read(fonts)?;
        Ok(package)
    }
    fn bytes(&mut self, path: &str) -> Result<Vec<u8>> {
        let file = self.archive.by_name(path).map_err(|_| invalid())?;
        let max = self.remaining.min(256 << 20);
        if file.size() > max {
            return Err(Error::new("Visio part too large"));
        }
        let mut buf = Vec::with_capacity(file.size() as usize);
        file.take(max + 1).read_to_end(&mut buf).map_err(|_| invalid())?;
        self.remaining = self.remaining.checked_sub(buf.len() as u64).ok_or_else(invalid)?;
        Ok(buf)
    }
    pub fn string(&mut self, path: &str) -> Result<String> {
        String::from_utf8(self.bytes(path)?).map_err(|_| invalid())
    }
    pub fn contains(&self, path: &str) -> bool {
        self.archive.index_for_name(path).is_some()
    }
    fn relationships(&mut self, path: &str) -> Result<Rels> {
        let file = rels_path(path);
        if !self.contains(&file) {
            return Ok(HashMap::new());
        }
        let source = self.string(&file)?;
        let doc = xml(&source)?;
        Ok(doc
            .root_element()
            .children()
            .filter(|n| n.attribute("TargetMode") != Some("External"))
            .filter_map(|r| Some((r.attribute("Id")?.to_owned(), target(path, r.attribute("Target")?)?)))
            .collect())
    }

    fn read(&mut self, fonts: &mut Fonts) -> Result<()> {
        let doc_xml = self.string("visio/document.xml")?;
        let document = xml(&doc_xml)?;
        let mut master_sources = Vec::new();
        let masters = "visio/masters/masters.xml";
        if self.contains(masters) {
            let index = self.string(masters)?;
            let rels = self.relationships(masters)?;
            for m in xml(&index)?.root_element().children().filter(|m| m.has_tag_name("Master")) {
                if let Some(path) = rel(m).and_then(|r| rels.get(r)) {
                    master_sources.push((id(m).ok_or_else(invalid)?, self.string(path)?));
                }
            }
        }
        let masters = master_sources.iter().map(|(id, src)| Ok((*id, xml(src)?))).collect::<Result<Vec<_>>>()?;
        let library = read::Library::new(&document, &masters);
        let pages = "visio/pages/pages.xml";
        let index = self.string(pages)?;
        let rels = self.relationships(pages)?;
        let mut images = HashMap::new();
        for p in xml(&index)?.root_element().children().filter(|p| p.has_tag_name("Page")) {
            let path = rel(p).and_then(|r| rels.get(r)).ok_or_else(invalid)?.clone();
            let content = self.string(&path)?;
            let doc = xml(&content)?;
            // Hidden and deleted shapes also reserve their IDs.
            self.highest_id = self
                .highest_id
                .max(doc.descendants().filter(|n| n.has_tag_name("Shape")).filter_map(id).max().unwrap_or(0));
            let mut media = HashMap::new();
            for (key, name) in self.relationships(&path)? {
                if name.starts_with("visio/media/") && self.contains(&name) {
                    if !images.contains_key(&name) {
                        images.insert(name.clone(), Arc::new(self.bytes(&name)?));
                    }
                    media.insert(key, images[&name].clone());
                }
            }
            let original = Arc::new(library.page(p, doc.root_element(), fonts, &media)?);
            self.sheets.push(Sheet { path, original });
        }
        if self.sheets.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn save(&mut self, path: &Path, scenes: &[Arc<Scene>], progress: &SaveProgress) -> Result<()> {
        if !is_vsdx(path) || path.is_dir() {
            return Err(Error::new("expected a .vsdx file"));
        }
        self.remaining = 512 << 20;
        let mut changes = write::changes(self, scenes)?;
        let temp = TempFile::near(path);
        let io = |e: std::io::Error| Error::new(io_message("cannot write file", &e));
        let zip_error = |e: zip::result::ZipError| Error::new(format!("cannot write Visio archive: {e}"));
        let mut output = ZipWriter::new(File::create_new(temp.path()).map_err(io)?);
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(1));
        let cancelled = || {
            if progress.cancel.load(Ordering::Relaxed) != 0 { Err(Error::new("saving was cancelled")) } else { Ok(()) }
        };
        for i in 0..self.archive.len() {
            cancelled()?;
            let entry = self.archive.by_index_raw(i).map_err(zip_error)?;
            if !changes.contains_key(entry.name()) {
                progress.written.fetch_add(entry.compressed_size() as i64, Ordering::Relaxed);
                output.raw_copy_file(entry).map_err(zip_error)?;
            }
        }
        for (name, data) in changes.drain() {
            output.start_file(name, options).map_err(zip_error)?;
            for piece in data.chunks(256 << 10) {
                cancelled()?;
                output.write_all(piece).map_err(io)?;
            }
        }
        let file = output.finish().map_err(zip_error)?;
        file.sync_all().map_err(io)?;
        drop(file);
        cancelled()?;
        temp.replace(path)
    }
}
pub fn is_vsdx(path: &Path) -> bool {
    path.extension().is_some_and(|s| s.eq_ignore_ascii_case("vsdx"))
}
