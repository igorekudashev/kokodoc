//! ZIP package operations shared by Visio and Word. Paths here are part names, never file paths.
use crate::{edits::io_message, save::TempFile};
use kokodoc_mupdf::{Error, Result, SaveProgress};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, Write},
    path::Path,
    sync::atomic::Ordering,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(crate) fn rels_path(path: &str) -> String {
    let (parent, file) = path.rsplit_once('/').unwrap_or(("", path));
    if parent.is_empty() { format!("_rels/{file}.rels") } else { format!("{parent}/_rels/{file}.rels") }
}
pub(crate) fn target(base: &str, link: &str) -> Option<String> {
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

/// Copy untouched entries without inflating them. Only a fully written file can replace the original.
pub(crate) fn save<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    path: &Path,
    mut changes: HashMap<String, Vec<u8>>,
    progress: &SaveProgress,
    format: &str,
) -> Result<()> {
    let temp = TempFile::near(path);
    let io = |e: std::io::Error| Error::new(io_message("cannot write file", &e));
    let zip_error = |e: zip::result::ZipError| Error::new(format!("cannot write {format} archive: {e}"));
    let mut output = ZipWriter::new(File::create_new(temp.path()).map_err(io)?);
    let options =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated).compression_level(Some(1));
    let cancelled = || {
        if progress.cancel.load(Ordering::Relaxed) != 0 { Err(Error::new("saving was cancelled")) } else { Ok(()) }
    };
    for i in 0..archive.len() {
        cancelled()?;
        let entry = archive.by_index_raw(i).map_err(zip_error)?;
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
            progress.written.fetch_add(piece.len() as i64, Ordering::Relaxed);
        }
    }
    let file = output.finish().map_err(zip_error)?;
    file.sync_all().map_err(io)?;
    drop(file);
    cancelled()?;
    temp.replace(path)
}
