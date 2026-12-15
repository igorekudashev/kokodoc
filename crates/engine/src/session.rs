//! An open document.
//!
//! The document itself lives on its own thread. The user interface holds a [`Session`], sends commands and
//! reads a [`Status`] snapshot; it never waits for the document. Pages without unsaved changes are read
//! from separate copies of the file (see [`crate::readers`]), so even a long save does not stop scrolling.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use koko_mupdf::{DocInfo, Document, Error, LIST_ANNOTS, LIST_WIDGETS, Link, OutlineItem, PageText, Result};

use crate::pages::{PageEntry, PageKey, PageTable};
use crate::readers::{Readers, Source};
use crate::render::Renderer;
use crate::search::TextIndex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Opening,
    /// The file is encrypted. `wrong` is set after an unsuccessful attempt.
    NeedsPassword {
        wrong: bool,
    },
    Ready,
    Failed(String),
}

/// What the user interface needs to know about a document; cheap to copy.
#[derive(Clone, Debug)]
pub struct Status {
    pub phase: Phase,
    pub path: Option<PathBuf>,
    pub info: DocInfo,
    pub pages: Arc<PageTable>,
    pub outline: Arc<Vec<OutlineItem>>,
    /// There is something to save.
    pub modified: bool,
    /// Titles of the steps that can be undone and redone.
    pub undo: Option<String>,
    pub redo: Option<String>,
    /// Grows with every change of `pages`.
    pub revision: u64,
}

/// Something worth telling the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// An operation failed: its title and the reason.
    Failed(String, String),
    Info(String),
}

/// Text and links of a page, loaded on demand.
#[derive(Debug, Default)]
pub struct PageDetails {
    pub text: PageText,
    pub links: Vec<Link>,
}

enum Details {
    Loading,
    Ready(Arc<PageDetails>),
}

type Task = Box<dyn FnOnce(&Document, &PageTable) + Send>;

enum Command {
    Password(String),
    /// Build the display list of a page with unsaved changes.
    List(PageKey),
    /// Read something from the main document.
    Read(Task),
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
    pub(crate) text_index: Mutex<TextIndex>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// Pages whose text is kept in memory.
const MAX_DETAILS: usize = 64;

impl Shared {
    /// Index of a page in the file on disk, if it has no unsaved changes.
    pub fn page_source(&self, key: PageKey) -> Option<u32> {
        let pages = self.status.lock().unwrap().pages.clone();
        pages.entries.iter().find(|e| e.key == key)?.source
    }

    pub(crate) fn request_list(&self, page: PageKey) {
        let _ = self.commands.send(Command::List(page));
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
        let _ = self.commands.send(Command::Read(Box::new(task)));
    }

    fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap());
        (self.wake)();
    }

    fn set_pages(&self, pages: PageTable) {
        self.update(|s| {
            s.pages = Arc::new(pages);
            s.revision += 1;
        });
    }

    fn notify(&self, notice: Notice) {
        self.notices.lock().unwrap().push(notice);
        (self.wake)();
    }

    /// Runs a reading task for a page: on a worker with its own copy of the file, or on the document
    /// thread when the page has unsaved changes.
    pub fn read_page(self: &Arc<Self>, page: PageKey, task: impl FnOnce(&Document, usize) + Send + 'static) {
        match self.page_source(page) {
            Some(index) => {
                let shared = self.clone();
                self.renderer.spawn_background(move || {
                    let _ = shared.readers.with(|doc| {
                        task(doc, index as usize);
                        Ok(())
                    });
                });
            }
            None => {
                self.read_document(move |doc, pages| {
                    if let Some(index) = pages.index_of(page) {
                        task(doc, index);
                    }
                });
            }
        }
    }
}

/// Handle of an open document. Dropping it closes the document.
pub struct Session {
    shared: Arc<Shared>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shared.commands.send(Command::Close);
        self.shared.renderer.forget_document(self.shared.id);
        self.shared.readers.set_source(None, 0, 1);
    }
}

impl Session {
    /// Starts opening a file. `wake` is called whenever the status changes.
    pub fn open(path: &Path, renderer: &Renderer, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let (commands, receiver) = channel();
        let shared = Arc::new(Shared {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            readers: Readers::new(),
            renderer: renderer.clone(),
            commands,
            status: Mutex::new(Status {
                phase: Phase::Opening,
                path: Some(path.to_owned()),
                info: DocInfo::default(),
                pages: Arc::default(),
                outline: Arc::default(),
                modified: false,
                undo: None,
                redo: None,
                revision: 0,
            }),
            notices: Mutex::default(),
            details: Mutex::default(),
            text_index: Mutex::default(),
            wake,
        });
        let actor = shared.clone();
        let path = path.to_owned();
        std::thread::Builder::new()
            .name("document".into())
            .stack_size(16 << 20)
            .spawn(move || Actor::run(actor, &receiver, &path))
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
        let _ = self.shared.commands.send(Command::Password(password.to_owned()));
    }

    /// Text between two positions (page and character), read in the background. `done` gets the result.
    pub fn collect_text(
        &self,
        first: (usize, usize),
        last: (usize, usize),
        done: impl FnOnce(String) + Send + 'static,
    ) {
        self.shared.read_document(move |doc, pages| {
            let mut out = String::new();
            for page in first.0..=last.0.min(pages.len().saturating_sub(1)) {
                let text = doc.page_text(page, None).unwrap_or_default();
                let start = if page == first.0 { first.1 } else { 0 };
                let end = if page == last.0 { last.1 } else { usize::MAX };
                for line in &text.lines {
                    let (a, b) = (line.first.max(start), (line.first + line.count).min(end));
                    if a < b {
                        if !out.is_empty() {
                            out.push_str("\r\n");
                        }
                        out.extend(text.chars[a..b].iter().map(|c| c.c));
                    }
                }
            }
            done(out);
        });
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
        self.shared.read_page(page, move |doc, index| {
            let found = PageDetails {
                text: doc.page_text(index, None).unwrap_or_default(),
                links: doc.page_links(index).unwrap_or_default(),
            };
            shared.details.lock().unwrap().insert(page, Details::Ready(Arc::new(found)));
            (shared.wake)();
        });
        None
    }
}

/// The document thread.
struct Actor {
    shared: Arc<Shared>,
    doc: Document,
    pages: PageTable,
}

impl Actor {
    fn run(shared: Arc<Shared>, commands: &Receiver<Command>, path: &Path) {
        let (doc, password) = match open(&shared, commands, path) {
            Ok(Some(opened)) => opened,
            Ok(None) => return,
            Err(e) => {
                shared.update(|s| s.phase = Phase::Failed(e.message));
                return;
            }
        };
        let mut actor = Actor { shared, doc, pages: PageTable::default() };
        if let Err(e) = actor.start(path, password) {
            actor.shared.update(|s| s.phase = Phase::Failed(e.message));
            return;
        }
        while let Ok(command) = commands.recv() {
            match command {
                Command::Close => break,
                Command::Password(_) => {}
                Command::List(page) => {
                    let list = match actor.pages.index_of(page) {
                        Some(index) => actor.doc.page_list(index, LIST_ANNOTS | LIST_WIDGETS, None),
                        None => Err(Error::new("the page no longer exists")),
                    };
                    actor.shared.renderer.finish_list(actor.shared.id, page, list);
                    (actor.shared.wake)();
                }
                Command::Read(task) => task(&actor.doc, &actor.pages),
            }
        }
    }

    /// Publishes the page list and starts measuring pages in the background.
    fn start(&mut self, path: &Path, password: Option<String>) -> Result<()> {
        let count = self.doc.page_count()?;
        if count == 0 {
            return Err(Error::new("the document has no pages"));
        }
        self.doc.enable_journal()?;
        let info = self.doc.info()?;
        let source = Source { path: path.to_owned(), password };
        self.shared.readers.set_source(Some(source), info.object_count, self.shared.renderer.threads());

        // The first pages are measured at once; until the rest is done they are assumed to be similar.
        let first = self.doc.page_infos(0, count.min(FIRST_MEASURED))?;
        self.pages.entries = (0..count).map(|i| PageEntry::guess(i as u32, &first[0])).collect();
        for (entry, info) in self.pages.entries.iter_mut().zip(&first) {
            entry.set_info(info);
        }
        self.shared.update(|s| {
            s.info = info;
            s.phase = Phase::Ready;
        });
        self.shared.set_pages(self.pages.clone());
        if let Ok(outline) = self.doc.outline() {
            self.shared.update(|s| s.outline = Arc::new(outline));
        }
        self.measure(FIRST_MEASURED.min(count));
        Ok(())
    }

    /// Reads the sizes of the remaining pages in chunks, so that a huge document is usable immediately.
    fn measure(&mut self, mut from: usize) {
        let count = self.pages.len();
        while from < count {
            let chunk = (count / 16).clamp(512, 8192).min(count - from);
            let Ok(infos) = self.doc.page_infos(from, chunk) else { return };
            for (entry, info) in self.pages.entries[from..].iter_mut().zip(&infos) {
                entry.set_info(info);
            }
            from += chunk;
            self.shared.set_pages(self.pages.clone());
        }
    }
}

const FIRST_MEASURED: usize = 64;

/// Opens the file, asking for a password as often as necessary. `None`: the user gave up.
fn open(shared: &Shared, commands: &Receiver<Command>, path: &Path) -> Result<Option<(Document, Option<String>)>> {
    let doc = Document::open(path)?;
    if !doc.needs_password() {
        return Ok(Some((doc, None)));
    }
    shared.update(|s| s.phase = Phase::NeedsPassword { wrong: false });
    loop {
        match commands.recv() {
            Ok(Command::Password(password)) => {
                if doc.authenticate(&password)? {
                    return Ok(Some((doc, Some(password))));
                }
                shared.update(|s| s.phase = Phase::NeedsPassword { wrong: true });
            }
            Ok(Command::Close) | Err(_) => return Ok(None),
            Ok(_) => {}
        }
    }
}

impl Shared {
    /// For operations added later: report a failure to the user.
    #[allow(dead_code)]
    fn fail(&self, title: &str, error: &Error) {
        self.notify(Notice::Failed(title.to_owned(), error.message.clone()));
    }
}
