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
use std::sync::{Arc, Weak};
use std::time::Duration;

use kokodoc_mupdf::{DocInfo, Document, Error, Matrix, OutlineItem, PageText, Point, Rect, SaveProgress};

use crate::actor::Actor;
use crate::attachments::{self, Attachment, FileChoice, PageFile};
use crate::drafts::{DraftEdit, PictureEdit};
use crate::edits::{Edit, Insertion, NewFile};
use crate::forms::{self, Field, FieldValue};
use crate::images::PictureSource;
use crate::objects::{Draft, Grouping, PageObjects, TextEdit};
use crate::pages::{FileId, PageId, PageKey, PageSource, PageTable};
use crate::print::{PrintJob, PrintProgress};
use crate::readers::Readers;
use crate::render::Renderer;
use crate::safety::{Mutex, guarded};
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
    Diagram,
    DeletePages,
    MovePages,
    RotatePages,
    InsertPages,
    AddText,
    EditText,
    AddPicture,
    ChangePicture,
    DeletePicture,
    FillForm,
    AttachFiles,
    DetachFile,
    Save,
    SaveAs,
    Extract,
    /// Writing an attached file to disk.
    SaveFile,
    Print,
    /// Undoing or redoing a step.
    Travel,
}

impl Action {
    /// Whether the list of attached files can be different after this step.
    pub(crate) fn touches_files(self) -> bool {
        matches!(self, Self::AttachFiles | Self::DetachFile | Self::InsertPages)
    }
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
    /// Files attached to the document.
    pub files: Arc<Vec<Attachment>>,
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
    /// Pages are being printed; everything else goes on meanwhile.
    pub printing: Option<Arc<PrintProgress>>,
    /// Grows with every change of `pages`.
    pub revision: u64,
}

/// Something worth telling the user.
#[derive(Clone, Debug)]
pub enum Notice {
    Failed(Action, String),
    Saved(PathBuf),
    Extracted(PathBuf),
    /// An attached file was written to disk.
    FileSaved(PathBuf),
    /// So many pages went to the printer.
    Printed(usize),
    /// New pages are in the document: the first one and their number.
    Inserted(PageId, usize),
    /// The last picture of this page is new.
    PictureAdded(PageId),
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

/// What a page offers besides its looks, loaded on demand.
#[derive(Debug, Default)]
pub struct PageDetails {
    pub text: PageText,
    pub links: Vec<PageLink>,
    pub files: Vec<PageFile>,
    /// Form fields that can be filled in.
    pub fields: Vec<Field>,
}

enum Details {
    Loading,
    Ready(Arc<PageDetails>),
}

enum Objects {
    Loading,
    Ready(Arc<PageObjects>),
}

type Task = Box<dyn FnOnce(&Document, &PageTable) + Send>;
type PageTask = Box<dyn FnOnce(Option<(&Document, usize)>, &dyn Fn(usize) -> Option<PageId>) + Send>;

pub(crate) enum Command {
    Word(crate::docx::Input),
    Diagram(PageId, Box<crate::vsdx::Change>),
    Lift(Option<(PageId, u32)>),
    PreviewLabel(PageId, u32, String, u64),
    Barrier(Box<dyn FnOnce() + Send>),
    Password(String),
    /// Build the display list of a page with unsaved changes.
    List(PageKey),
    /// Read something from the main document.
    Read(Task),
    Edit(Edit),
    /// The next version of something that is being changed, with its number.
    Draft(DraftEdit, u64),
    /// The change is complete; it is kept or taken back.
    FinishDraft(bool),
    /// Change a text in one step.
    ChangeText(TextEdit),
    Undo,
    Redo,
    Save,
    SaveAs(PathBuf),
    Extract(Vec<PageId>, PathBuf),
    SaveFile(FileChoice, PathBuf),
    Print(Box<PrintJob>),
    /// A file was written in the background.
    Written(Action, PathBuf, Result<(), Error>),
    /// Write a copy at once, whatever else is going on: the program cannot continue.
    Rescue(PathBuf, Sender<Result<(), Error>>),
    Close,
}

impl Command {
    /// What to call the command when something goes wrong.
    pub fn action(&self) -> Option<Action> {
        Some(match self {
            Self::Word(_) => Action::EditText,
            Self::Diagram(_, change) => change.action(),
            Self::PreviewLabel(..) => Action::EditText,
            Self::Lift(_) | Self::Barrier(_) => return None,
            Self::Edit(edit) => edit.action(),
            Self::Draft(DraftEdit::Text(_), _) | Self::ChangeText(_) | Self::FinishDraft(_) => Action::EditText,
            Self::Draft(DraftEdit::Picture { .. }, _) => Action::ChangePicture,
            Self::Save => Action::Save,
            Self::SaveAs(_) => Action::SaveAs,
            Self::Extract(..) => Action::Extract,
            Self::SaveFile(..) => Action::SaveFile,
            Self::Print(_) => Action::Print,
            Self::Written(action, ..) => *action,
            Self::Undo | Self::Redo => Action::Travel,
            Self::Password(_) | Self::List(_) | Self::Read(_) | Self::Rescue(..) | Self::Close => return None,
        })
    }
}

pub struct Shared {
    pub(crate) word: Option<Box<crate::docx::Word>>,
    pub(crate) diagrams: Option<Box<crate::vsdx::Diagrams>>,
    pub id: u64,
    pub readers: Readers,
    renderer: Renderer,
    commands: Sender<Command>,
    status: Mutex<Status>,
    notices: Mutex<Vec<Notice>>,
    details: Mutex<HashMap<PageKey, Details>>,
    objects: Mutex<HashMap<(PageKey, Grouping), Objects>>,
    pub(crate) draft: Mutex<Option<Arc<Draft>>>,
    /// Which pages of the document the pages of a file are: links are stored as numbers in their file.
    pub(crate) origins: Mutex<HashMap<FileId, Arc<Vec<PageId>>>>,
    pub(crate) text_index: Mutex<TextIndex>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

/// Pages whose text is kept in memory, and pages whose objects are.
const MAX_DETAILS: usize = 64;
const MAX_OBJECTS: usize = 16;
/// Pages read by one task of the document thread, so that other commands can come in between.
const CHUNK: usize = 8;

impl Shared {
    /// Where a page can be read without the document thread.
    pub fn page_source(&self, key: PageKey) -> Option<PageSource> {
        let pages = self.status.lock().pages.clone();
        pages.entries.iter().find(|e| e.key == key)?.source
    }

    pub(crate) fn send(&self, command: Command) {
        if let Some(word) = &self.word {
            word.queued(&command);
        }
        let _ = self.commands.send(command);
    }

    pub fn status(&self) -> Status {
        // A worker publishes the changed status before lowering the pending count.
        // Check the count first so a Save or Close immediately after an edit cannot miss both.
        let pending =
            self.diagrams.as_ref().is_some_and(|d| d.pending()) || self.word.as_ref().is_some_and(|w| w.changing());
        let mut status = self.status.lock().clone();
        if pending {
            status.modified = true;
        }
        status
    }

    pub fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    /// Internal hyperlinks may point to different pages after Word repaginates.
    pub(crate) fn invalidate_links(&self) {
        self.details.lock().retain(|_, d| matches!(d,Details::Ready(p) if p.links.is_empty()));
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
        f(&mut self.status.lock());
        (self.wake)();
    }

    pub(crate) fn notify(&self, notice: Notice) {
        self.notices.lock().push(notice);
        (self.wake)();
    }

    /// How many threads can read unchanged pages at the same time.
    pub(crate) fn reading_threads(&self) -> usize {
        let file = self.status.lock().pages.entries.iter().find_map(|e| e.source).map(|s| s.file);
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
                let origin = shared.origins.lock().get(&source.file).cloned().unwrap_or_default();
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
                // Somebody may be waiting for all pages.
                let _ = guarded(|| {
                    work(table.index_of(key).map(|index| (doc, index)), number);
                    Ok(())
                });
            }
            shared.read_changed(rest, work);
        });
    }
}

/// Handle of an open document. Dropping it closes the document.
pub struct Session {
    shared: Arc<Shared>,
}

/// All documents that were opened and not closed yet.
static OPEN: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// A document with changes that are not in a file.
pub struct Unsaved {
    shared: Arc<Shared>,
}

/// Documents that would lose something if the program ended now.
pub fn unsaved() -> Vec<Unsaved> {
    let open: Vec<Arc<Shared>> = OPEN.lock().iter().filter_map(Weak::upgrade).collect();
    open.into_iter().filter(|shared| shared.status().modified).map(|shared| Unsaved { shared }).collect()
}

impl Unsaved {
    /// The user's file; `None` for a new document.
    pub fn path(&self) -> Option<PathBuf> {
        self.shared.status().path
    }

    /// Writes a copy with all changes; for the case that the program cannot continue.
    pub fn write_copy(&self, path: &Path, patience: Duration) -> Result<(), Error> {
        let (answer, receiver) = channel();
        self.shared.send(Command::Rescue(path.to_owned(), answer));
        receiver.recv_timeout(patience).unwrap_or_else(|_| Err(Error::new("the document does not answer")))
    }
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
        let diagram = path.as_deref().is_some_and(crate::vsdx::is_vsdx);
        let docx = path.as_deref().is_some_and(crate::docx::is_docx);
        let shared = Arc::new(Shared {
            word: docx.then(Box::default),
            diagrams: diagram.then(Box::default),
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
                files: Arc::default(),
                modified: false,
                needs_name: path.is_none(),
                signed: false,
                undo: None,
                redo: None,
                busy: None,
                printing: None,
                revision: 0,
            }),
            notices: Mutex::default(),
            details: Mutex::default(),
            objects: Mutex::default(),
            draft: Mutex::default(),
            origins: Mutex::default(),
            text_index: Mutex::default(),
            wake,
        });
        let mut open = OPEN.lock();
        open.retain(|other| other.strong_count() > 0);
        open.push(Arc::downgrade(&shared));
        drop(open);
        let actor = shared.clone();
        std::thread::Builder::new()
            .name("document".into())
            .stack_size(16 << 20)
            .spawn(move || match path {
                Some(path) if docx => crate::docx::run(actor, &receiver, path),
                Some(path) if diagram => crate::vsdx::run(actor, &receiver, path),
                path => Actor::run(actor, &receiver, path, files),
            })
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
        std::mem::take(&mut self.shared.notices.lock())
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

    /// Draws a picture on a page, in the middle or at a place given in points from the upper left corner.
    pub fn add_picture(&self, page: PageId, source: PictureSource, at: Option<Point>) {
        if self.is_diagram() {
            let at = at.unwrap_or(Point::new(100., 100.));
            return self.change_diagram(page, crate::vsdx::Change::Picture { replace: None, source, at });
        }
        self.change_picture(page, PictureEdit::Add { source, at });
    }

    /// Moves, scales or turns a picture: `matrix` maps the unit square (y up) to the page. Pictures are
    /// counted as in [`Session::page_objects`] for this key.
    pub fn place_picture(&self, page: PageId, key: PageKey, picture: usize, matrix: Matrix) {
        self.change_picture(page, PictureEdit::Place { key, picture, matrix });
    }

    pub fn replace_picture(&self, page: PageId, key: PageKey, picture: usize, source: PictureSource) {
        self.change_picture(page, PictureEdit::Replace { key, picture, source });
    }

    pub fn remove_picture(&self, page: PageId, key: PageKey, picture: usize) {
        self.change_picture(page, PictureEdit::Remove { key, picture });
    }

    fn change_picture(&self, page: PageId, edit: PictureEdit) {
        self.shared.send(Command::Edit(Edit::Picture(page, edit)));
    }

    /// Changes the contents of a form field; see [`Field::index`].
    pub fn fill_field(&self, page: PageId, field: usize, value: FieldValue) {
        self.shared.send(Command::Edit(Edit::Fill(page, field, value)));
    }

    /// Attaches files to the document.
    pub fn attach_files(&self, files: Vec<PathBuf>) {
        self.shared.send(Command::Edit(Edit::Attach(files)));
    }

    /// Removes an attached file; see [`Attachment::key`].
    pub fn detach_file(&self, key: Vec<u8>) {
        self.shared.send(Command::Edit(Edit::Detach(key)));
    }

    /// Changes a text in one step.
    pub fn change_text(&self, edit: TextEdit) {
        self.shared.send(Command::ChangeText(edit));
    }

    /// Shows the next version of a text that is being edited; [`Session::draft`] tells when it is on the
    /// page. All versions together become one step.
    pub fn draft_text(&self, edit: TextEdit, number: u64) {
        self.shared.send(Command::Draft(DraftEdit::Text(edit), number));
    }

    /// The same for a picture that is being dragged; see [`Session::place_picture`].
    pub fn draft_picture(&self, page: PageId, key: PageKey, picture: usize, matrix: Matrix, number: u64) {
        self.shared.send(Command::Draft(DraftEdit::Picture { page, key, picture, matrix }, number));
    }

    /// Ends what drafts have begun; `keep` makes the last version a step of the history.
    pub fn finish_draft(&self, keep: bool) {
        self.shared.send(Command::FinishDraft(keep));
    }

    /// State of what is being edited.
    pub fn draft(&self) -> Option<Arc<Draft>> {
        self.shared.draft.lock().clone()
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

    /// Writes an attached file to disk.
    pub fn save_file(&self, file: FileChoice, path: &Path) {
        self.shared.send(Command::SaveFile(file, path.to_owned()));
    }

    /// Prints pages in the background; see [`Status::printing`].
    pub fn print(&self, job: PrintJob) {
        self.shared.send(Command::Print(Box::new(job)));
    }

    /// Stops the running save or extraction.
    pub fn cancel(&self) {
        if let Some(busy) = self.status().busy {
            busy.progress.cancel();
        }
    }

    /// Calls `done` when everything that was asked for until now has been carried out, except for work that goes
    /// on in the background: see [`Status::busy`] and [`Status::printing`].
    pub fn when_done(&self, done: impl FnOnce() + Send + 'static) {
        self.shared.send(Command::Barrier(Box::new(done)));
    }

    /// Pictures and texts of a page that can be edited; `None` while they are being loaded.
    pub fn page_objects(&self, page: PageKey, grouping: Grouping) -> Option<Arc<PageObjects>> {
        if self.is_diagram() {
            return None;
        }
        let mut objects = self.shared.objects.lock();
        match objects.get(&(page, grouping)) {
            Some(Objects::Ready(o)) => return Some(o.clone()),
            Some(Objects::Loading) => return None,
            None => {}
        }
        if objects.len() >= MAX_OBJECTS {
            objects.retain(|_, o| matches!(o, Objects::Loading));
        }
        objects.insert((page, grouping), Objects::Loading);
        drop(objects);
        let shared = self.shared.clone();
        let finish = move |read: Option<PageObjects>| {
            let mut all = shared.objects.lock();
            match read {
                Some(read) => all.insert((page, grouping), Objects::Ready(Arc::new(read))),
                None => all.remove(&(page, grouping)),
            };
            drop(all);
            (shared.wake)();
        };
        if let Some(word) = &self.shared.word {
            let snapshot = word.page(page);
            self.shared.renderer.spawn_background(move || {
                finish(snapshot.map(|p| guarded(|| Ok(p.objects(grouping))).unwrap_or_default()));
            });
        } else {
            self.shared.read_page(
                page,
                Box::new(move |found, _| {
                    finish(found.map(|(doc, index)| PageObjects::read(doc, index, grouping).unwrap_or_default()));
                }),
            );
        }
        None
    }

    /// Text, links and more of a page; `None` while they are being loaded.
    pub fn page_details(&self, page: PageKey) -> Option<Arc<PageDetails>> {
        if let Some(diagrams) = &self.shared.diagrams {
            return diagrams.scene(page).map(|scene| scene.details());
        }
        let mut details = self.shared.details.lock();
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
        if let Some(word) = &self.shared.word {
            let snapshot = word.page(page);
            let targets = word.targets();
            self.shared.renderer.spawn_background(move || {
                if let Some(p) = snapshot {
                    let details = guarded(|| Ok(p.details(&targets))).unwrap_or_default();
                    shared.details.lock().insert(page, Details::Ready(Arc::new(details)));
                } else {
                    shared.details.lock().remove(&page);
                }
                shared.wake();
            });
            return None;
        }
        let task: PageTask = Box::new(move |found, id_of| {
            let details = found.map(|(doc, index)| {
                let links = doc.page_links(index).unwrap_or_default().into_iter().map(|link| PageLink {
                    rect: link.rect,
                    target: link.page.and_then(|(page, y)| Some((id_of(page)?, y))),
                    uri: link.uri,
                });
                let text = doc.page_text(index, None).unwrap_or_default();
                let (files, fields) = match (doc.page_object(index), doc.page_info(index)) {
                    (Ok(page), Ok(info)) => {
                        (attachments::on_page(&page, &info.to_view), forms::on_page(doc, &page, &info.to_view))
                    }
                    _ => Default::default(),
                };
                Details::Ready(Arc::new(PageDetails { text, links: links.collect(), files, fields }))
            });
            let mut all = shared.details.lock();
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
