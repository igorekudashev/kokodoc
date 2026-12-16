//! A clone of the ZIP directory is cheap. Independent cursors let drawing and printing
//! fetch just the visible media even during a save, including after replacing the file.
use super::{invalid, is_docx, read::xml};
use crate::{edits::io_message, images::PictureSource, opc};
use kokodoc_mupdf::{Drawing, Error, Matrix, Result, SaveProgress};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::{FileExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
};
use zip::ZipArchive;

const LIMIT: u64 = 256 << 20;
fn large() -> Error {
    Error::new("Word part too large")
}

#[derive(Clone)]
enum Source {
    Memory(Arc<Vec<u8>>),
    Disk(Arc<File>),
}

#[derive(Clone)]
struct Input {
    source: Source,
    at: u64,
    length: u64,
}

impl Seek for Input {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
            SeekFrom::End(n) => self.length.checked_add_signed(n),
        };
        self.at = next.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = match &self.source {
            Source::Memory(data) => data.get(self.at as usize..).unwrap_or_default().read(buf)?,
            Source::Disk(file) => file.seek_read(buf, self.at)?,
        };
        self.at += n as u64;
        Ok(n)
    }
}

fn bytes(zip: &mut ZipArchive<Input>, name: &str, budget: u64) -> Result<Vec<u8>> {
    let entry = zip.by_name(name).map_err(|_| invalid())?;
    let limit = budget.min(LIMIT);
    if entry.size() > limit {
        return Err(large());
    }
    let mut out = Vec::with_capacity(entry.size() as usize);
    entry.take(limit + 1).read_to_end(&mut out).map_err(|_| invalid())?;
    if out.len() as u64 > limit {
        return Err(large());
    }
    Ok(out)
}

#[derive(Clone)]
pub(super) struct Stored {
    archive: ZipArchive<Input>,
    path: String,
}

#[derive(Clone)]
pub(super) enum Media {
    Original(Arc<Stored>),
    Added { data: Arc<Vec<u8>>, extension: &'static str },
}

impl Media {
    pub fn draw(&self, d: &mut Drawing, matrix: &Matrix) -> Result<()> {
        let flip = Matrix::new(1., 0., 0., -1., 0., 1.).then(matrix);
        match self {
            Self::Original(part) => d.image(&flip, &bytes(&mut part.archive.clone(), &part.path, LIMIT)?)?,
            Self::Added { data, .. } => d.image(&flip, data)?,
        };
        Ok(())
    }

    pub fn new(source: PictureSource) -> Result<(Self, [u32; 2])> {
        let bad = || Error::new("unsupported Word picture");
        let (data, extension, size) = source.office_picture(bad)?;
        if data.len() as u64 > LIMIT {
            return Err(large());
        }
        Ok((Self::Added { data, extension }, size))
    }
}

#[derive(Default)]
pub(super) struct Links {
    pub parts: HashMap<String, String>,
    pub urls: HashMap<String, Arc<str>>,
    pub roles: HashMap<String, String>,
}

pub(super) struct Package {
    zip: ZipArchive<Input>,
    pub main: String,
    pub source: String,
    pub links: Links,
    pub signed: bool,
    pub length: u64,
    remaining: u64,
}

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let io = |e| Error::new(io_message("cannot open file", &e));
        let file = File::open(path).map_err(io)?;
        let length = file.metadata().map_err(io)?.len();
        let source = if length <= 32 << 20 {
            let mut data = Vec::with_capacity(length as usize);
            file.take(length).read_to_end(&mut data).map_err(io)?;
            Source::Memory(Arc::new(data))
        } else {
            Source::Disk(Arc::new(File::options().read(true).share_mode(1 | 4).open(path).map_err(io)?))
        };
        let zip = ZipArchive::new(Input { source, at: 0, length }).map_err(|_| invalid())?;
        let signed = zip.file_names().any(|name| name.starts_with("_xmlsignatures/"));
        let mut p = Self {
            zip,
            signed,
            length,
            remaining: 512 << 20,
            main: String::new(),
            source: String::new(),
            links: Links::default(),
        };
        let main = p.relationships("")?.roles.remove("officeDocument").unwrap_or_else(|| "word/document.xml".into());
        p.source = p.string(&main)?;
        p.links = p.relationships(&main)?;
        p.main = main;
        Ok(p)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.zip.index_for_name(name).is_some()
    }

    pub fn string(&mut self, name: &str) -> Result<String> {
        let data = bytes(&mut self.zip, name, self.remaining)?;
        self.remaining -= data.len() as u64;
        String::from_utf8(data).map_err(|_| invalid())
    }

    pub fn related(&mut self, role: &str, default: &str) -> Result<String> {
        let name = self.links.roles.get(role).cloned().unwrap_or_else(|| default.into());
        if self.contains(&name) { self.string(&name) } else { Ok("<empty/>".into()) }
    }

    pub fn relationships(&mut self, base: &str) -> Result<Links> {
        let mut links = Links::default();
        let name = opc::rels_path(base);
        if !self.contains(&name) {
            return Ok(links);
        }
        let source = self.string(&name)?;
        for r in xml(&source)?.root_element().children().filter(|n| n.is_element()) {
            let (Some(id), Some(path)) = (r.attribute("Id"), r.attribute("Target")) else { continue };
            let role = r.attribute("Type").unwrap_or("").rsplit('/').next().unwrap_or("");
            if r.attribute("TargetMode").is_some_and(|s| s.eq_ignore_ascii_case("External")) {
                if role == "hyperlink" && ["https://", "http://", "mailto:"].iter().any(|s| path.starts_with(s)) {
                    links.urls.insert(id.into(), path.into());
                }
            } else if let Some(target) = opc::target(base, path) {
                links.roles.insert(role.into(), target.clone());
                links.parts.insert(id.into(), target);
            }
        }
        Ok(links)
    }

    pub fn media(&self, path: &str) -> Option<Media> {
        self.contains(path).then(|| Media::Original(Arc::new(Stored { archive: self.zip.clone(), path: path.into() })))
    }

    pub fn save(&mut self, path: &Path, book: &super::Book, progress: &SaveProgress) -> Result<()> {
        if !is_docx(path) || path.is_dir() {
            return Err(Error::new("expected a .docx file"));
        }
        self.remaining = 512 << 20;
        let changes = super::write::changes(self, book)?;
        opc::save(&mut self.zip, path, changes, progress, "Word")
    }
}
