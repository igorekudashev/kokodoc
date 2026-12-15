//! An open document.
//!
//! The document itself lives on its own thread (see [`crate::actor`]). The user interface holds a
//! [`Session`], sends commands and reads a [`Status`] snapshot; it never waits for the document. Pages
//! without unsaved changes are read from separate copies of the file (see [`crate::readers`]), so even a long
//! operation does not stop scrolling.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use koko_mupdf::{DocInfo, Document, Error, OutlineItem, PageText, Rect, SaveProgress};

use crate::actor::Actor;
use crate::edits::{Edit, Insertion, NewFile};
use crate::pages::{FileId, PageId, PageKey, PageSource, PageTable};
use crate::readers::Readers;
use crate::render::Renderer;
use crate::search::TextIndex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Opening,
    /// A file is encrypted. `wrong` is set after an unsuccessful attempt.
    NeedsPassword {
        file: PathBuf,
        wrong: bool,
    },
    Ready,
    Failed(String),
}

/// What the user asked for; the interface has the words for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    DeletePages,
    MovePages,
    RotatePages,
    InsertPages,
    Save,
    SaveAs,
    Extract,
}

/// An operation that takes a while.
#[derive(Clone, Debug)]
pub struct Busy {
    pub action: Action,
    pub progress: Arc<SaveProgress>,
    /// Approximate number of bytes that will be written; 0 if unknown.
    pub expected: u64,
}

/// What the user interface needs to know about a document; cheap to copy.
#[derive(Clone, Debug)]
pub struct Status {
    pub phase: Phase,
    /// The user's file; `None` for a new document.
    pub path: Option<PathBuf>,
    pub info: DocInfo,
    pub pages: Arc<PageTable>,
    pub outline: Arc<Vec<OutlineItem>>,
    /// There is something to save.
    pub modified: bool,
    /// The document cannot be saved under its present name: it is new, or the file is damaged.
    pub needs_name: bool,
    /// The file carries an electronic signature that changes would make invalid.
    pub signed: bool,
    /// The steps that can be undone and redone.
    pub undo: Option<Action>,
    pub redo: Option<Action>,
    pub busy: Option<Busy>,
    /// Grows with every change of `pages`.
    pub revision: u64,
}

/// Something worth telling the user.
#[derive(Clone, Debug)]
pub enum Notice {
    Failed(Action, String),
    Saved(PathBuf),
    Extracted(PathBuf),
    /// New pages are in the document: the first one and their number.
    Inserted(PageId, usize),
    /// File number `file` of an insertion is encrypted. Nothing was inserted; repeat it with the password.
    PasswordNeeded {
        insertion: Insertion,
        file: usize,
        wrong: bool,
    },
}

/// A link to a place in the document or to an address.
#[derive(Clone, Debug, PartialEq)]
pub struct PageLink {
    pub rect: Rect,
    /// Page and distance from its top.
    pub target: Option<(PageId, f32)>,
    pub uri: String,
}

/// Text and links of a page, loaded on demand.
#[derive(Debug, Default)]
pub struct PageDetails {
    pub text: PageText,
    pub links: Vec<PageLink>,
}

enum Details {
    Loading,
    Ready(Arc<PageDetails>),
}

type Task = Box<dyn FnOnce(&Document, &PageTable) + Send>;
type PageTask = Box<dyn FnOnce(Option<(&Document, usize)>, &dyn Fn(usize) -> Option<PageId>) + Send>;

pub(crate) enum Command {
    Password(String),
    /// Build the display list of a page with unsaved changes.
    List(PageKey),
    /// Read something from the main document.
    Read(Task),
    Edit(Edit),
    Undo,
    Redo,
    Save,
    SaveAs(PathBuf),
    Extract(Vec<PageId>, PathBuf),
    /// A file was written in the background.
    Written(Action, PathBuf, Result<(), Error>),
    Close,
}

pub struct Shared {
    pub id: u64,
    pub readers: Readers,
    renderer: Renderer,
    commands: Sender<Command>,
    status: Mutex<Status>,
    notices: Mutex<Vec<Notice>>,
    details: Mutex<HashMap<PageKey, Details>>,
    /// Which pages of the document the pages of a file are: links are stored as numbers in their file.
    pub(crate) origins: Mutex<HashMap<FileId, Arc<Vec<PageId>>>>,
    pub(crate) text_index: Mutex<TextIndex>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// Pages whose text is kept in memory.
const MAX_DETAILS: usize = 64;
/// Pages read by one task of the document thread, so that other commands can come in between.
const CHUNK: usize = 8;

impl Shared {
    /// Where a page can be read without the document thread.
    pub fn page_source(&self, key: PageKey) -> Option<PageSource> {
        let pages = self.status.lock().unwrap().pages.clone();
        pages.entries.iter().find(|e| e.key == key)?.source
    }

    pub(crate) fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    /// Makes the user interface look at the new state.
    pub fn wake(&self) {
        (self.wake)();
    }

    /// Runs a reading task on the document thread.
    pub(crate) fn read_document(&self, task: impl FnOnce(&Document, &PageTable) + Send + 'static) {
        self.send(Command::Read(Box::new(task)));
    }

    pub(crate) fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
        (self.wake)();
    }

    pub(crate) fn notify(&self, notice: Notice) {
        self.notices.lock().unwrap().push(notice);
        (self.wake)();
    }

    /// How many threads can read unchanged pages at the same time.
    pub(crate) fn reading_threads(&self) -> usize {
        let file = self.status.lock().unwrap().pages.entries.iter().find_map(|e| e.source).map(|s| s.file);
        self.renderer.background_threads().min(file.map_or(1, |f| self.readers.limit(f)))
    }

    /// Reads a page: on a worker with its own copy of the file, or on the document thread when the page has
    /// unsaved changes. The task gets the document, the index of the page in it, and a function that tells
    /// which page of the open document another index means; or nothing if the page no longer exists.
    fn read_page(self: &Arc<Self>, page: PageKey, task: PageTask) {
        if self.page_source(page).is_none() {
            return self.read_changed_page(page, task);
        }
        let shared = self.clone();
        self.renderer.spawn_background(move || {
            let mut task = Some(task);
            if let Some(source) = shared.page_source(page) {
                let origin = shared.origins.lock().unwrap().get(&source.file).cloned().unwrap_or_default();
                shared.readers.with(source.file, |doc| {
                    if let Some(task) = task.take() {
                        task(Some((doc, source.index as usize)), &|i| origin.get(i).copied());
                    }
                    Ok(())
                });
            }
            // The file was closed in the meantime, because the document has been saved.
            if let Some(task) = task {
                shared.read_changed_page(page, task);
            }
        });
    }

    fn read_changed_page(&self, page: PageKey, task: PageTask) {
        self.read_document(move |doc, pages| {
            let found = pages.index_of(page).map(|index| (doc, index));
            task(found, &|i| pages.entries.get(i).map(|e| e.id));
        });
    }

    /// Calls `work` for pages that other threads can read; every page comes with a number that is passed on.
    /// Returns the numbers of pages whose file has been closed in the meantime.
    pub(crate) fn read_sources(
        &self,
        pages: &[(usize, PageSource)],
        mut work: impl FnMut(&Document, usize, usize),
    ) -> Vec<usize> {
        let mut left = Vec::new();
        for group in pages.chunk_by(|a, b| a.1.file == b.1.file) {
            let read = self.readers.with(group[0].1.file, |doc| {
                for &(number, source) in group {
                    work(doc, source.index as usize, number);
                }
                Ok(())
            });
            if !matches!(read, Some(Ok(()))) {
                left.extend(group.iter().map(|(number, _)| *number));
            }
        }
        left
    }

    /// The same for pages that only the document thread can read. Pages that no longer exist are reported
    /// without a document.
    pub(crate) fn read_changed(
        self: &Arc<Self>,
        mut pages: Vec<(usize, PageKey)>,
        work: impl Fn(Option<(&Document, usize)>, usize) + Send + 'static,
    ) {
        if pages.is_empty() {
            return;
        }
        let rest = pages.split_off(pages.len().min(CHUNK));
        let shared = self.clone();
        self.read_document(move |doc, table| {
            for (number, key) in pages {
                work(table.index_of(key).map(|index| (doc, index)), number);
            }
            shared.read_changed(rest, work);
        });
    }
}

/// Handle of an open document. Dropping it closes the document.
pub struct Session {
    shared: Arc<Shared>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.send(Command::Close);
        self.shared.renderer.forget_document(self.shared.id);
        self.shared.readers.keep_only(None);
    }
}

impl Session {
    /// Starts opening a file. `wake` is called whenever the status changes.
    pub fn open(path: &Path, renderer: &Renderer, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::start(Some(path.to_owned()), Vec::new(), renderer, wake)
    }

    /// Starts putting a new document together from PDF files and pictures.
    pub fn create(files: Vec<PathBuf>, renderer: &Renderer, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::start(None, files, renderer, wake)
    }

    fn start(
        path: Option<PathBuf>,
        files: Vec<PathBuf>,
        renderer: &Renderer,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let (commands, receiver) = channel();
        let shared = Arc::new(Shared {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            readers: Readers::default(),
            renderer: renderer.clone(),
            commands,
            status: Mutex::new(Status {
                phase: Phase::Opening,
                path: path.clone(),
                info: DocInfo::default(),
                pages: Arc::default(),
                outline: Arc::default(),
                modified: false,
                needs_name: path.is_none(),
                signed: false,
                undo: None,
                redo: None,
                busy: None,
                revision: 0,
            }),
            notices: Mutex::default(),
            details: Mutex::default(),
            origins: Mutex::default(),
            text_index: Mutex::default(),
            wake,
        });
        let actor = shared.clone();
        std::thread::Builder::new()
            .name("document".into())
            .stack_size(16 << 20)
            .spawn(move || Actor::run(actor, &receiver, path, files))
            .expect("cannot start a thread");
        Self { shared }
    }

    pub fn id(&self) -> u64 {
        self.shared.id
    }

    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    pub fn status(&self) -> Status {
        self.shared.status()
    }

    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut self.shared.notices.lock().unwrap())
    }

    pub fn enter_password(&self, password: &str) {
        self.shared.send(Command::Password(password.to_owned()));
    }

    // ---- changes: each call is one step that can be undone ----

    pub fn delete_pages(&self, pages: Vec<PageId>) {
        self.shared.send(Command::Edit(Edit::Delete(pages)));
    }

    /// Moves pages, in their present order, in front of another page or to the end.
    pub fn move_pages(&self, pages: Vec<PageId>, before: Option<PageId>) {
        self.shared.send(Command::Edit(Edit::Move { pages, before }));
    }

    /// Turns pages clockwise.
    pub fn rotate_pages(&self, pages: Vec<PageId>, quarters: i32) {
        self.shared.send(Command::Edit(Edit::Rotate { pages, quarters }));
    }

    /// Inserts an empty page with the size of its neighbour.
    pub fn insert_blank(&self, before: Option<PageId>) {
        self.shared.send(Command::Edit(Edit::Blank { before }));
    }

    /// Inserts all pages of PDF files, and pictures as pages of their own.
    pub fn insert_files(&self, files: Vec<PathBuf>, before: Option<PageId>) {
        let files = files.into_iter().map(|path| NewFile { path, password: None }).collect();
        self.insert(Insertion { files, before });
    }

    pub fn insert(&self, insertion: Insertion) {
        self.shared.send(Command::Edit(Edit::Files(insertion)));
    }

    pub fn undo(&self) {
        self.shared.send(Command::Undo);
    }

    pub fn redo(&self) {
        self.shared.send(Command::Redo);
    }

    // ---- files ----

    /// Adds the changes to the file. Not possible if [`Status::needs_name`] is set.
    pub fn save(&self) {
        self.shared.send(Command::Save);
    }

    /// Writes a complete new file without remains of earlier versions and continues with it.
    pub fn save_as(&self, path: &Path) {
        self.shared.send(Command::SaveAs(path.to_owned()));
    }

    /// Writes some pages to a file of their own.
    pub fn extract(&self, pages: Vec<PageId>, path: &Path) {
        self.shared.send(Command::Extract(pages, path.to_owned()));
    }

    /// Stops the running save or extraction.
    pub fn cancel(&self) {
        if let Some(busy) = self.status().busy {
            busy.progress.cancel();
        }
    }

    /// Text and links of a page; `None` while they are being loaded.
    pub fn page_details(&self, page: PageKey) -> Option<Arc<PageDetails>> {
        let mut details = self.shared.details.lock().unwrap();
        match details.get(&page) {
            Some(Details::Ready(d)) => return Some(d.clone()),
            Some(Details::Loading) => return None,
            None => {}
        }
        if details.len() >= MAX_DETAILS {
            // Pages on screen are asked for again in the next frame.
            details.retain(|_, d| matches!(d, Details::Loading));
        }
        details.insert(page, Details::Loading);
        drop(details);
        let shared = self.shared.clone();
        let task: PageTask = Box::new(move |found, id_of| {
            let details = found.map(|(doc, index)| {
                let links = doc.page_links(index).unwrap_or_default().into_iter().map(|link| PageLink {
                    rect: link.rect,
                    target: link.page.and_then(|(page, y)| Some((id_of(page)?, y))),
                    uri: link.uri,
                });
                let text = doc.page_text(index, None).unwrap_or_default();
                Details::Ready(Arc::new(PageDetails { text, links: links.collect() }))
            });
            let mut all = shared.details.lock().unwrap();
            match details {
                Some(details) => all.insert(page, details),
                None => all.remove(&page),
            };
            drop(all);
            (shared.wake)();
        });
        self.shared.read_page(page, task);
        None
    }
}
