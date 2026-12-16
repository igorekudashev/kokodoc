//! Writing files: adding changes to the document's file, complete new files, extracting pages.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use kokodoc_mupdf::{Document, Encryption, Error, Result, SaveOptions, SaveProgress};

use crate::actor::Actor;
use crate::attachments::{self, FileChoice};
use crate::content::Editor;
use crate::drafts::OUTDATED;
use crate::edits::{WRONG_PASSWORD, io_message};
use crate::pages::PageId;
use crate::readers::{Contents, Source};
use crate::safety::{INTERNAL, guarded};
use crate::session::{Action, Busy, Command, Notice};

/// A file that disappears when it is no longer needed.
pub(crate) struct TempFile {
    path: PathBuf,
}

impl TempFile {
    /// Next to a file that will be replaced, so that renaming is enough in the end.
    pub(crate) fn near(target: &Path) -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        Self { path: target.with_file_name(format!("~{name}.{}-{number}.tmp", std::process::id())) }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Puts the file in the place of another one, which either stays as it is or is replaced completely.
    pub(crate) fn replace(self, target: &Path) -> Result<()> {
        if std::fs::rename(&self.path, target).is_ok() {
            return Ok(());
        }
        // Some file systems do not replace a file that is still being read (by this program, for example):
        // there the old one can step aside first.
        let error = |e: std::io::Error| Error::new(io_message("cannot replace file", &e));
        let aside = Self::near(target);
        std::fs::rename(target, &aside.path).map_err(error)?;
        std::fs::rename(&self.path, target).map_err(|e| {
            let _ = std::fs::rename(&aside.path, target);
            error(e)
        })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// An independent copy of a document with all its changes.
pub(crate) struct Snapshot {
    doc: Document,
    /// Large changes, read by `doc`.
    _changes: TempFile,
}

impl Snapshot {
    pub fn document(&self) -> &Document {
        &self.doc
    }
}

/// Settings for complete files: without unused objects, compressed, protected like the original.
fn complete() -> SaveOptions {
    SaveOptions { garbage: 2, compress: true, use_object_streams: true, encryption: Encryption::Keep }
}

/// Removing unused objects follows references recursively; a long list of bookmarks goes deep.
const SAVE_STACK: usize = 256 << 20;

/// Writes a document to a temporary file that has no damages, and opens it. Objects that cannot be read are left
/// out.
pub(crate) fn rewrite(doc: Document, password: Option<String>) -> Result<(TempFile, Source, Document)> {
    doc.repair()?;
    let repaired = TempFile::near(&std::env::temp_dir().join("kokodoc"));
    let options = SaveOptions { garbage: 1, use_object_streams: false, ..complete() };
    let file = repaired.path().to_owned();
    let thread = std::thread::Builder::new().name("repair".into()).stack_size(SAVE_STACK);
    let write = thread.spawn(move || doc.save_full(&file, &options, None)).expect("cannot start a thread");
    write.join().unwrap_or_else(|_| Err(Error::new("the file is too damaged to be changed")))?;
    let source = Source { contents: Contents::File(repaired.path().to_owned()), password };
    let doc = source.open()?;
    Ok((repaired, source, doc))
}

impl Actor {
    /// Changes can only be added to an intact file. A damaged one is first written anew to a temporary file,
    /// which from then on takes its place.
    pub(crate) fn prepare(&mut self) -> Result<()> {
        let Some(base) = self.base.as_ref().filter(|_| self.base_file.is_none()) else { return Ok(()) };
        if self.doc.info()?.can_save_incrementally {
            return Ok(());
        }
        let (repaired, source, doc) = rewrite(base.open()?, self.password.clone())?;
        if doc.page_count()? != self.pages.len() {
            return Err(Error::new("the file is too damaged to be changed"));
        }
        doc.enable_journal()?;
        self.doc = doc;
        self.editor = Editor::default();
        self.base = Some(source);
        self.base_file = Some(repaired);
        Ok(())
    }

    fn begin(&self, action: Action, expected: u64) -> Arc<SaveProgress> {
        let progress = Arc::new(SaveProgress::default());
        let busy = Busy { action, progress: progress.clone(), expected };
        self.shared.update(|s| s.busy = Some(busy));
        progress
    }

    /// Path of the file the document reads from.
    fn base_path(&self) -> Option<&Path> {
        match &self.base {
            Some(Source { contents: Contents::File(path), .. }) => Some(path),
            _ => None,
        }
    }

    pub(crate) fn save(&mut self) {
        let Some(path) = self.path.clone().filter(|_| self.base_file.is_none()) else {
            return self.fail(Action::Save, Error::new("changes cannot be appended to this file"));
        };
        let progress = self.begin(Action::Save, 0);
        let saved = self.doc.save_changes(&path, Some(&progress)).and_then(|_| self.doc.info());
        match saved {
            Ok(info) => {
                self.mark_saved();
                self.shared.update(|s| {
                    s.busy = None;
                    s.info = info;
                    s.signed = false;
                });
                self.use_file(&info);
                self.shared.notify(Notice::Saved(path));
            }
            Err(e) => {
                self.shared.update(|s| s.busy = None);
                self.fail(Action::Save, e);
            }
        }
    }

    /// `near`: changes that are too large for memory go to a file next to this one.
    pub(crate) fn snapshot(&self, near: &Path, progress: &SaveProgress) -> Result<Snapshot> {
        let spare = TempFile::near(near);
        if let Some(base) = self.base.as_ref().filter(|_| !self.is_modified()) {
            let doc = base.open()?;
            if self.doc.info()?.was_repaired {
                doc.repair()?;
            }
            return Ok(Snapshot { doc, _changes: spare });
        }
        let file_len = self.doc.info()?.file_size;
        let changes = self.doc.changes(spare.path(), Some(progress))?;
        let doc = Document::open_with_changes(self.base_path(), file_len, &changes)?;
        if doc.needs_password() && !doc.authenticate(self.password.as_deref().unwrap_or_default())? {
            return Err(Error::new(WRONG_PASSWORD));
        }
        Ok(Snapshot { doc, _changes: spare })
    }

    /// Writes a file on a thread of its own, which reports back with [`Command::Written`]. The thread puts
    /// the file in its place even if the document is closed in the meantime.
    fn write(
        &mut self,
        action: Action,
        target: PathBuf,
        progress: Arc<SaveProgress>,
        work: impl FnOnce(&Path, &SaveProgress) -> Result<()> + Send + 'static,
    ) {
        self.writing = true;
        let shared = self.shared.clone();
        let write = move || {
            let temp = TempFile::near(&target);
            let result = guarded(|| work(temp.path(), &progress)).and_then(|()| temp.replace(&target));
            shared.send(Command::Written(action, target, result));
        };
        let thread = std::thread::Builder::new().name("save".into()).stack_size(SAVE_STACK);
        thread.spawn(write).expect("cannot start a thread");
    }

    pub(crate) fn save_as(&mut self, target: PathBuf) {
        let size = self.doc.info().map_or(0, |i| i.file_size.max(0) as u64);
        let progress = self.begin(Action::SaveAs, size);
        match self.snapshot(&target, &progress) {
            Ok(copy) => self.write(Action::SaveAs, target, progress, move |file, progress| {
                copy.doc.forget_removed_pages()?;
                copy.doc.save_full(file, &complete(), Some(progress))
            }),
            Err(e) => self.written(Action::SaveAs, target, Err(e)),
        }
    }

    /// Writes a copy with all changes at once and leaves everything else as it is.
    pub(crate) fn write_copy(&mut self, target: &Path) -> Result<()> {
        self.finish_draft(true);
        let copy = self.snapshot(target, &SaveProgress::default())?;
        let temp = TempFile::near(target);
        let file = temp.path().to_owned();
        let thread = std::thread::Builder::new().name("copy".into()).stack_size(SAVE_STACK);
        let write = thread.spawn(move || copy.doc.save_full(&file, &complete(), None)).expect("cannot start a thread");
        write.join().unwrap_or_else(|_| Err(Error::new(INTERNAL)))?;
        temp.replace(target)
    }

    pub(crate) fn extract(&mut self, pages: &[PageId], target: PathBuf) {
        let wanted: HashSet<PageId> = pages.iter().copied().collect();
        let entries = self.pages.entries.iter().enumerate();
        let pages: Vec<usize> = entries.filter(|(_, e)| wanted.contains(&e.id)).map(|(i, _)| i).collect();
        let size = self.doc.info().map_or(0, |i| i.file_size.max(0) as u64);
        let progress = self.begin(Action::Extract, size * pages.len() as u64 / self.pages.len().max(1) as u64);
        let file = self.base_path().map(Path::to_owned);
        let title = self.path.as_deref().and_then(Path::file_stem).unwrap_or_default().to_string_lossy().into_owned();
        match self.snapshot(&target, &progress) {
            Ok(copy) => self.write(Action::Extract, target, progress, move |temp, progress| {
                let new = Document::create()?;
                // The contents go directly from file to file.
                let base = file.map(|f| new.attach_file(&f, false)).transpose()?.flatten();
                new.copy_pages(0, &copy.doc, base, &pages, &title)?;
                new.save_full(temp, &complete(), Some(progress))
            }),
            Err(e) => self.written(Action::Extract, target, Err(e)),
        }
    }

    /// Writes an attached file to disk.
    pub(crate) fn save_file(&mut self, file: &FileChoice, target: PathBuf) {
        let result = (|| {
            let contents = match file {
                FileChoice::Listed(key) => attachments::listed(&self.doc, key)?,
                FileChoice::OnPage(page, index) => {
                    let page = self.pages.index_of_id(*page).ok_or_else(|| Error::new(OUTDATED))?;
                    attachments::pinned(&self.doc.page_object(page)?, *index)?
                }
            };
            let size = contents.get("Params").and_then(|p| p.get("Size")?.as_int()).unwrap_or(0);
            let progress = self.begin(Action::SaveFile, size.max(0) as u64);
            let temp = TempFile::near(&target);
            contents.write_stream(temp.path(), &progress)?;
            temp.replace(&target)
        })();
        self.shared.update(|s| s.busy = None);
        match result {
            Ok(()) => self.shared.notify(Notice::FileSaved(target)),
            Err(e) => self.fail(Action::SaveFile, e),
        }
    }

    /// A file was written, or could not be.
    pub(crate) fn written(&mut self, action: Action, target: PathBuf, result: Result<()>) {
        self.writing = false;
        let result = match (action, result) {
            (Action::SaveAs, Ok(())) => self.continue_with(&target).map(|()| Notice::Saved(target)),
            (_, Ok(())) => Ok(Notice::Extracted(target)),
            (_, Err(e)) => Err(e),
        };
        self.shared.update(|s| s.busy = None);
        match result {
            Ok(notice) => self.shared.notify(notice),
            Err(e) => self.fail(action, e),
        }
    }

    /// From now on the document is the file that was just written. It has the same pages, but its objects
    /// have other numbers, so the history starts anew.
    fn continue_with(&mut self, file: &Path) -> Result<()> {
        let source = Source { contents: Contents::File(file.to_owned()), password: self.password.clone() };
        let doc = source.open()?;
        if doc.page_count()? != self.pages.len() {
            return Err(Error::new("the written file does not have all pages"));
        }
        doc.enable_journal()?;
        let info = doc.info()?;
        self.doc = doc;
        self.editor = Editor::default();
        self.base = Some(source);
        self.base_file = None;
        self.path = Some(file.to_owned());
        self.forget_history();
        let outline = Arc::new(self.doc.outline().unwrap_or_default());
        self.shared.update(|s| {
            s.path = Some(file.to_owned());
            s.info = info;
            s.needs_name = false;
            s.signed = false;
            s.outline = outline;
        });
        self.use_file(&info);
        self.publish_files();
        Ok(())
    }
}
