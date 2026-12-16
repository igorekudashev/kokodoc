//! The document thread: carries out commands one after the other and keeps the history of changes.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use kokodoc_mupdf::{DocInfo, Document, Error, LIST_ANNOTS, LIST_WIDGETS, Obj, PageInfo, Result};

use crate::attachments;
use crate::content::Editor;
use crate::drafts::{self, OUTDATED, OpenDraft, PictureEdit};
use crate::edits::{self, Edit, Insertion, NewFile, PasswordNeeded};
use crate::pages::{FileId, PageEntry, PageId, PageKey, PageSource, PageTable};
use crate::readers::{Contents, Source};
use crate::rescue;
use crate::safety::guarded;
use crate::save::{self, TempFile};
use crate::session::{Action, Command, Notice, Phase, Shared};

/// One step of the history. MuPDF keeps the old objects; this is the same for the list of pages. Undoing and
/// redoing both exchange the contents of the step with the present state.
struct Step {
    action: Action,
    pages: OldPages,
}

enum OldPages {
    /// Some pages looked different.
    Some(Vec<(usize, PageEntry)>),
    /// Pages came, went or moved.
    All(Vec<PageEntry>),
}

impl OldPages {
    fn new(old: Vec<PageEntry>, new: &[PageEntry]) -> Self {
        if old.len() == new.len() && old.iter().zip(new).all(|(a, b)| a.id == b.id) {
            Self::Some(old.into_iter().enumerate().filter(|(i, e)| e.key != new[*i].key).collect())
        } else {
            Self::All(old)
        }
    }

    fn exchange(&mut self, pages: &mut Vec<PageEntry>) {
        match self {
            Self::All(old) => std::mem::swap(old, pages),
            Self::Some(old) => old.iter_mut().for_each(|(i, e)| std::mem::swap(e, &mut pages[*i])),
        }
    }
}

pub(crate) struct Actor {
    pub(crate) shared: Arc<Shared>,
    pub(crate) doc: Document,
    /// The file `doc` reads from; `None` for a new document. Not the user's file if that one is damaged.
    pub(crate) base: Option<Source>,
    /// The base is a temporary file, deleted at the end.
    pub(crate) base_file: Option<TempFile>,
    /// The user's file.
    pub(crate) path: Option<PathBuf>,
    pub(crate) password: Option<String>,
    pub(crate) pages: PageTable,
    /// Where pages with a certain appearance can be read by other threads.
    pub(crate) sources: HashMap<PageKey, PageSource>,
    steps: Vec<Step>,
    position: usize,
    /// Position in the history that corresponds to the file on disk.
    saved_at: Option<usize>,
    /// A copy of the document is being written by another thread.
    pub(crate) writing: bool,
    /// Changes contents of pages; knows the objects it has made in this document.
    pub(crate) editor: Editor,
    /// Text that is being edited right now.
    pub(crate) draft: Option<OpenDraft>,
}

const FIRST_MEASURED: usize = 64;

impl Actor {
    pub(crate) fn run(shared: Arc<Shared>, commands: &Receiver<Command>, path: Option<PathBuf>, files: Vec<PathBuf>) {
        let started = guarded(|| match &path {
            Some(path) => Self::open(&shared, commands, path),
            None => Self::create(&shared, commands, files),
        });
        let mut actor = match started {
            Ok(Some(actor)) => actor,
            Ok(None) => return,
            Err(e) => return shared.update(|s| s.phase = Phase::Failed(e.message)),
        };
        let mut waiting = VecDeque::new();
        while let Some(command) = waiting.pop_front().or_else(|| commands.recv().ok()) {
            if matches!(command, Command::Close) {
                break;
            }
            waiting.extend(commands.try_iter());
            // Somebody who types fast only needs to see the latest version.
            let next = waiting.iter().find(|c| !matches!(c, Command::List(_) | Command::Read(_) | Command::Barrier(_)));
            if matches!((&command, next), (Command::Draft(..), Some(Command::Draft(..)))) {
                continue;
            }
            actor.obey(command);
        }
    }

    /// Carries out a command. A panic costs only this command, not the document with its unsaved changes.
    fn obey(&mut self, command: Command) {
        let action = command.action();
        let written = matches!(command, Command::Written(..));
        let done = guarded(|| {
            self.execute(command);
            Ok(())
        });
        if let Err(e) = done {
            self.recover(written);
            if let Some(action) = action {
                self.fail(action, e);
            }
        }
    }

    /// Goes back to the last state that is known to be good. Operations that were open have taken themselves
    /// back already, except for a draft, which belongs to this state.
    fn recover(&mut self, written: bool) {
        self.writing &= !written;
        if !self.writing {
            self.shared.update(|s| s.busy = None);
        }
        if self.draft.is_none() {
            *self.shared.draft.lock() = None;
            if let Ok((position, _)) = self.doc.undo_state() {
                (self.position..position).for_each(|_| drop(self.doc.undo()));
                (position..self.position).for_each(|_| drop(self.doc.redo()));
            }
        }
        self.publish(true);
        self.publish_files();
    }

    fn execute(&mut self, command: Command) {
        match command {
            Command::Barrier(done) => done(),
            Command::Close
            | Command::Password(_)
            | Command::Lift(_)
            | Command::Word(_)
            | Command::Diagram(..)
            | Command::PreviewLabel(..) => {}
            Command::List(page) => {
                let list = match (self.draft.as_ref().and_then(|d| d.layer(page)), self.pages.index_of(page)) {
                    (Some(list), _) => Ok(list),
                    (None, Some(index)) => {
                        guarded(|| self.doc.page_list(index, LIST_ANNOTS | LIST_WIDGETS, None).map(Arc::new))
                    }
                    (None, None) => Err(Error::new("the page no longer exists")),
                };
                self.shared.renderer().finish_list(self.shared.id, page, list);
                self.shared.wake();
            }
            Command::Read(task) => task(&self.doc, &self.pages),
            Command::Written(action, path, result) => self.written(action, path, result),
            Command::Rescue(path, answer) => drop(answer.send(guarded(|| self.write_copy(&path)))),
            // While a copy is being written, the document has to stay as it is.
            _ if self.writing => {}
            Command::Draft(edit, number) => self.draft(&edit, number),
            Command::FinishDraft(keep) => self.finish_draft(keep),
            Command::ChangeText(edit) => self.change_text(&edit),
            other => {
                self.finish_draft(true);
                match other {
                    Command::Edit(edit) => self.edit(edit),
                    Command::Undo => self.travel(false),
                    Command::Redo => self.travel(true),
                    Command::Save => self.save(),
                    Command::SaveAs(path) => self.save_as(path),
                    Command::Extract(pages, path) => self.extract(&pages, path),
                    Command::SaveFile(file, path) => self.save_file(&file, path),
                    Command::Print(job) => self.print(*job),
                    _ => {}
                }
            }
        }
    }

    // ---- opening ----

    fn new(shared: &Arc<Shared>, doc: Document, base: Option<Source>, path: Option<PathBuf>) -> Self {
        Self {
            shared: shared.clone(),
            doc,
            password: base.as_ref().and_then(|b| b.password.clone()),
            base,
            base_file: None,
            path,
            pages: PageTable::default(),
            sources: HashMap::new(),
            steps: Vec::new(),
            position: 0,
            saved_at: Some(0),
            writing: false,
            editor: Editor::default(),
            draft: None,
        }
    }

    /// Opens a file and publishes its pages. `None`: the user gave up.
    fn open(shared: &Arc<Shared>, commands: &Receiver<Command>, path: &Path) -> Result<Option<Self>> {
        let source = Source { contents: Contents::File(path.to_owned()), password: None };
        let Some((doc, source)) = open_with_password(shared, commands, source, path)? else { return Ok(None) };
        let info = doc.info()?;
        if info.was_repaired && !rescue::is_complete(&doc) {
            return Self::rescue(shared, doc, source, path).map(Some);
        }
        match Self::show(shared, doc, source.clone(), path, None, info)? {
            Some(actor) => Ok(Some(actor)),
            None => Self::rescue(shared, source.open()?, source, path).map(Some),
        }
    }

    /// Publishes the pages of an opened file. `None`: some of them cannot be found.
    fn show(
        shared: &Arc<Shared>,
        doc: Document,
        source: Source,
        path: &Path,
        base_file: Option<TempFile>,
        info: DocInfo,
    ) -> Result<Option<Self>> {
        // The first pages are measured at once; until the rest is done they are assumed to be similar.
        let count = doc.page_count().unwrap_or(0);
        let first = doc.page_infos(0, count.min(FIRST_MEASURED))?;
        // Reading the pages can show that the file is damaged, and MuPDF may have repaired it on the way.
        let found_damage = doc.info()?.was_repaired && !info.was_repaired;
        if first.is_empty() || first.iter().any(PageInfo::is_missing) || found_damage {
            return Ok(None);
        }
        let guess = |i: usize| {
            let known = first.get(i);
            PageEntry { measured: known.is_some(), ..PageEntry::new(known.unwrap_or(&first[0])) }
        };
        doc.enable_journal()?;
        let mut actor = Self::new(shared, doc, Some(source), Some(path.to_owned()));
        actor.base_file = base_file;
        actor.pages.entries = (0..count).map(guess).collect();
        shared.update(|s| {
            s.info = info;
            s.needs_name = !info.can_save_incrementally;
        });
        actor.use_file(&info);
        shared.update(|s| s.phase = Phase::Ready);
        actor.publish_files();
        let outline = actor.doc.outline().unwrap_or_default();
        let signed = is_signed(&actor.doc).unwrap_or(false);
        shared.update(|s| {
            s.outline = Arc::new(outline);
            s.signed = signed;
        });
        Ok(actor.measure(first.len()).then_some(actor))
    }

    /// Opens a file in which pages are missing. Those that can be found go to a file of their own, so that all
    /// threads see the same.
    fn rescue(shared: &Arc<Shared>, doc: Document, source: Source, path: &Path) -> Result<Self> {
        doc.repair()?;
        if !rescue::is_complete(&doc) {
            rescue::rescue_pages(&doc)?;
        }
        let (file, source, doc) = save::rewrite(doc, source.password)?;
        let info = DocInfo { was_repaired: true, can_save_incrementally: false, ..doc.info()? };
        let actor = Self::show(shared, doc, source, path, Some(file), info)?;
        actor.ok_or_else(|| Error::new("the document has no pages"))
    }

    /// Reads the sizes of the remaining pages in chunks, so that a huge document is usable immediately.
    /// `false`: a page cannot be found.
    fn measure(&mut self, mut from: usize) -> bool {
        let count = self.pages.len();
        while from < count {
            let chunk = (count / 16).clamp(512, 8192).min(count - from);
            let Ok(infos) = self.doc.page_infos(from, chunk) else { return false };
            if infos.iter().any(PageInfo::is_missing) {
                return false;
            }
            for (entry, info) in self.pages.entries[from..].iter_mut().zip(&infos) {
                entry.set_info(info);
            }
            from += chunk;
            self.publish(false);
        }
        true
    }

    /// Puts a new document together.
    fn create(shared: &Arc<Shared>, commands: &Receiver<Command>, files: Vec<PathBuf>) -> Result<Option<Self>> {
        let mut actor = Self::new(shared, Document::create()?, None, None);
        let mut insertion =
            Insertion { files: files.into_iter().map(|path| NewFile { path, password: None }).collect(), before: None };
        let mut added = Vec::new();
        loop {
            // The history starts with the complete document, so this is not recorded.
            match edits::insert_files(&actor.doc, &mut actor.pages.entries, &insertion, &mut added)? {
                None => break,
                Some(PasswordNeeded { file, wrong }) => {
                    actor.doc = Document::create()?;
                    actor.pages.entries.clear();
                    added.clear();
                    shared.update(|s| {
                        s.phase = Phase::NeedsPassword { file: insertion.files[file].path.clone(), wrong };
                    });
                    let Some(password) = next_password(commands) else { return Ok(None) };
                    insertion.files[file].password = Some(password);
                }
            }
        }
        if actor.pages.is_empty() {
            return Err(Error::new("the document has no pages"));
        }
        actor.use_added(added);
        actor.saved_at = None;
        actor.doc.enable_journal()?;
        let info = actor.doc.info()?;
        shared.update(|s| {
            s.info = info;
            s.phase = Phase::Ready;
        });
        actor.publish(true);
        actor.publish_files();
        Ok(Some(actor))
    }

    /// Lets other threads read the pages from the file on disk, which has the same pages as the document.
    /// Files that were in use before are closed.
    pub(crate) fn use_file(&mut self, info: &DocInfo) {
        let Some(base) = &self.base else { return };
        let file = FileId::new();
        let threads = self.shared.renderer().threads();
        self.shared.readers.add(file, base.clone(), info.object_count, threads);
        let page = |(i, e): (usize, &PageEntry)| (e.key, PageSource { file, index: i as u32 });
        self.sources = self.pages.entries.iter().enumerate().map(page).collect();
        let ids = self.pages.entries.iter().map(|e| e.id).collect();
        *self.shared.origins.lock() = HashMap::from([(file, Arc::new(ids))]);
        self.publish(false);
        self.shared.readers.keep_only(Some(file));
    }

    /// Lets other threads read inserted pages from the files they came from.
    fn use_added(&mut self, added: Vec<edits::Added>) {
        let threads = self.shared.renderer().threads();
        for file in added {
            let id = FileId::new();
            self.shared.readers.add(id, file.source, file.objects, threads);
            let source = |(i, key): (usize, &PageKey)| (*key, PageSource { file: id, index: i as u32 });
            self.sources.extend(file.keys.iter().enumerate().map(source));
            self.shared.origins.lock().insert(id, Arc::new(file.ids));
        }
    }

    // ---- history ----

    /// Shows the present state to everybody.
    pub(crate) fn publish(&mut self, with_outline: bool) {
        for entry in &mut self.pages.entries {
            entry.source = self.sources.get(&entry.key).copied();
        }
        let outline = with_outline.then(|| Arc::new(self.doc.outline().unwrap_or_default()));
        let pages = Arc::new(self.pages.clone());
        let modified = self.is_modified();
        let undo = self.position.checked_sub(1).map(|i| self.steps[i].action);
        let redo = self.steps.get(self.position).map(|s| s.action);
        self.shared.update(|s| {
            s.pages = pages;
            s.revision += 1;
            s.modified = modified;
            (s.undo, s.redo) = (undo, redo);
            if let Some(outline) = outline {
                s.outline = outline;
            }
        });
    }

    pub(crate) fn publish_files(&self) {
        let files = attachments::list(&self.doc);
        if *self.shared.status().files != files {
            self.shared.update(|s| s.files = Arc::new(files));
        }
    }

    /// Tells the user that something could not be done.
    pub(crate) fn fail(&self, action: Action, error: Error) {
        if error.message != OUTDATED {
            self.shared.notify(Notice::Failed(action, error.message));
        }
    }

    fn edit(&mut self, edit: Edit) {
        let action = edit.action();
        match edit {
            Edit::Delete(pages) => self.change(action, |doc, entries| edits::delete(doc, entries, &pages)),
            Edit::Rotate { pages, quarters } => {
                self.change(action, |doc, entries| edits::rotate(doc, entries, &pages, quarters))
            }
            Edit::Move { pages, before } => {
                self.change(action, |doc, entries| edits::move_pages(doc, entries, &pages, before))
            }
            Edit::Blank { before } => {
                self.change(action, |doc, entries| edits::insert_blank(doc, entries, before));
                self.announce_new();
            }
            Edit::Fill(page, field, value) => {
                let mut editor = std::mem::take(&mut self.editor);
                self.change(action, |doc, entries| edits::fill(doc, &mut editor.fonts, entries, page, field, &value));
                self.editor = editor;
            }
            #[cfg(test)]
            Edit::Mistake => self.change(action, |doc, entries| {
                edits::insert_blank(doc, entries, None)?;
                entries.clear();
                panic!("on purpose");
            }),
            Edit::Attach(files) => self.change(action, |doc, _| attachments::attach(doc, &files)),
            Edit::Detach(key) => self.change(action, |doc, _| attachments::detach(doc, &key)),
            Edit::Picture(page, edit) => {
                let mut editor = std::mem::take(&mut self.editor);
                let result = self
                    .try_change(action, |doc, entries| drafts::change_picture(doc, &mut editor, entries, page, &edit));
                self.editor = editor;
                match result {
                    Err(e) => self.fail(action, e),
                    Ok(()) if matches!(edit, PictureEdit::Add { .. }) => {
                        self.shared.notify(Notice::PictureAdded(page));
                    }
                    Ok(()) => {}
                }
            }
            Edit::Files(insertion) => {
                let mut added = Vec::new();
                let mut question = None;
                let result = self.try_change(action, |doc, entries| {
                    question = edits::insert_files(doc, entries, &insertion, &mut added)?;
                    // An error takes back what was inserted so far.
                    if question.is_some() { Err(Error::new("a password is needed")) } else { Ok(()) }
                });
                match (question, result) {
                    (Some(PasswordNeeded { file, wrong }), _) => {
                        self.shared.notify(Notice::PasswordNeeded { insertion, file, wrong });
                    }
                    (None, Err(e)) => self.fail(action, e),
                    (None, Ok(())) => {
                        self.use_added(added);
                        self.publish(false);
                        self.announce_new();
                    }
                }
            }
        }
    }

    /// Tells the interface which pages the last step has brought.
    fn announce_new(&self) {
        let Some(Step { pages: OldPages::All(old), .. }) = self.position.checked_sub(1).map(|i| &self.steps[i]) else {
            return;
        };
        let known: std::collections::HashSet<PageId> = old.iter().map(|e| e.id).collect();
        let mut new = self.pages.entries.iter().filter(|e| !known.contains(&e.id));
        if let Some(first) = new.next() {
            self.shared.notify(Notice::Inserted(first.id, 1 + new.count()));
        }
    }

    /// Makes one undoable step.
    fn change(&mut self, action: Action, f: impl FnOnce(&Document, &mut Vec<PageEntry>) -> Result<()>) {
        if let Err(e) = self.try_change(action, f) {
            self.fail(action, e);
        }
    }

    fn try_change(
        &mut self,
        action: Action,
        f: impl FnOnce(&Document, &mut Vec<PageEntry>) -> Result<()>,
    ) -> Result<()> {
        self.prepare()?;
        let mut entries = self.pages.entries.clone();
        let before = self.doc.undo_state()?.0;
        self.doc.operation(&format!("{action:?}"), |doc| f(doc, &mut entries))?;
        if self.doc.undo_state()?.0 == before {
            return Ok(()); // nothing to change
        }
        let old = std::mem::replace(&mut self.pages.entries, entries);
        // These steps leave the text of the pages as it was.
        if matches!(action, Action::RotatePages | Action::FillForm) {
            let mut texts = self.shared.text_index.lock();
            old.iter()
                .zip(&self.pages.entries)
                .filter(|(a, b)| a.key != b.key)
                .for_each(|(a, b)| texts.copy(a.key, b.key));
        }
        let pages = OldPages::new(old, &self.pages.entries);
        let structural = matches!(pages, OldPages::All(_));
        self.add_step(Step { action, pages });
        self.publish(structural);
        if action.touches_files() {
            self.publish_files();
        }
        Ok(())
    }

    fn add_step(&mut self, step: Step) {
        self.steps.truncate(self.position);
        self.saved_at = self.saved_at.filter(|&at| at <= self.position);
        self.steps.push(step);
        self.position += 1;
    }

    /// How many steps can be undone.
    pub(crate) fn steps_done(&self) -> usize {
        self.position
    }

    /// Adds a finished operation to the history. `old`: how the changed pages looked before.
    pub(crate) fn remember(&mut self, action: Action, old: Vec<(usize, PageEntry)>) {
        self.add_step(Step { action, pages: OldPages::Some(old) });
    }

    fn travel(&mut self, forward: bool) {
        let at = if forward { self.position } else { self.position.wrapping_sub(1) };
        let Some(step) = self.steps.get_mut(at) else { return };
        if let Err(e) = if forward { self.doc.redo() } else { self.doc.undo() } {
            let action = step.action;
            return self.fail(action, e);
        }
        step.pages.exchange(&mut self.pages.entries);
        let structural = matches!(step.pages, OldPages::All(_));
        let files = step.action.touches_files();
        self.position = if forward { self.position + 1 } else { at };
        self.publish(structural);
        if files {
            self.publish_files();
        }
    }

    pub(crate) fn is_modified(&self) -> bool {
        self.saved_at != Some(self.position) || self.draft.as_ref().is_some_and(OpenDraft::is_applied)
    }

    /// The file on disk now is what is in memory.
    pub(crate) fn mark_saved(&mut self) {
        self.saved_at = Some(self.position);
    }

    /// Starts a new history.
    pub(crate) fn forget_history(&mut self) {
        self.steps.clear();
        self.position = 0;
        self.saved_at = Some(0);
    }
}

fn next_password(commands: &Receiver<Command>) -> Option<String> {
    loop {
        match commands.recv() {
            Ok(Command::Password(password)) => return Some(password),
            Ok(Command::Close) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

/// Opens a file, asking for a password as often as necessary. `None`: the user gave up.
fn open_with_password(
    shared: &Shared,
    commands: &Receiver<Command>,
    mut source: Source,
    path: &Path,
) -> Result<Option<(Document, Source)>> {
    let Contents::File(file) = &source.contents else { unreachable!("documents are opened from files") };
    let doc = Document::open(file)?;
    let mut wrong = false;
    while doc.needs_password() {
        shared.update(|s| s.phase = Phase::NeedsPassword { file: path.to_owned(), wrong });
        let Some(password) = next_password(commands) else { return Ok(None) };
        if doc.authenticate(&password)? {
            source.password = Some(password);
            break;
        }
        wrong = true;
    }
    Ok(Some((doc, source)))
}

/// Whether somebody has signed the document.
fn is_signed(doc: &Document) -> Result<bool> {
    fn signed_below(fields: &Obj, depth: usize, budget: &mut usize) -> bool {
        fields.items().iter().any(|field| {
            if *budget == 0 || depth > 16 {
                return false;
            }
            *budget -= 1;
            let is_signature = field.get_inheritable("FT").is_some_and(|t| t.is_name("Sig"));
            is_signature && field.get("V").is_some_and(|v| v.is_dict())
                || field.get("Kids").is_some_and(|kids| signed_below(&kids, depth + 1, budget))
        })
    }
    let form = doc.trailer()?.get("Root").and_then(|r| r.get("AcroForm"));
    let Some(form) = form else { return Ok(false) };
    let mut budget = 20_000;
    Ok(form.get("SigFlags").and_then(|f| f.as_int()).unwrap_or(0) & 1 != 0
        && form.get("Fields").is_some_and(|fields| signed_below(&fields, 0, &mut budget)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kokodoc_mupdf::{Encryption, SaveOptions};

    use super::*;
    use crate::render::Renderer;
    use crate::safety::INTERNAL;
    use crate::session::{Session, unsaved};

    fn wait(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(20), "{what} takes too long");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A panic in the middle of a command takes back this command and nothing else.
    #[test]
    fn mistakes_cost_one_command() {
        let dir = std::env::temp_dir().join("kokodoc-engine-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mistakes.pdf");
        let new = Document::create().unwrap();
        (0..3).for_each(|_| edits::insert_blank(&new, &mut Vec::new(), None).unwrap());
        let options =
            SaveOptions { garbage: 0, compress: false, use_object_streams: false, encryption: Encryption::Keep };
        new.save_full(&file, &options, None).unwrap();

        let renderer = Renderer::new(|| {});
        let session = Session::open(&file, &renderer, Arc::new(|| {}));
        wait("opening", || session.status().phase == Phase::Ready && session.status().pages.len() == 3);
        session.insert_blank(None);
        wait("inserting", || session.status().pages.len() == 4);

        session.shared().send(Command::Edit(Edit::Mistake));
        session.shared().send(Command::Read(Box::new(|_, _| panic!("on purpose"))));
        wait("the message", || {
            session.take_notices().iter().any(|n| matches!(n, Notice::Failed(_, m) if m == INTERNAL))
        });
        session.when_done({
            let shared = session.shared().clone();
            move || shared.notify(Notice::Printed(0))
        });
        wait("the mark", || session.take_notices().iter().any(|n| matches!(n, Notice::Printed(0))));
        let status = session.status();
        assert_eq!((status.pages.len(), status.modified, status.undo), (4, true, Some(Action::InsertPages)));
        assert!(status.busy.is_none() && status.redo.is_none());

        // Everything still works: the history, copies in an emergency, saving.
        session.undo();
        wait("undoing", || session.status().pages.len() == 3);
        session.redo();
        wait("redoing", || session.status().pages.len() == 4);
        let copy = dir.join("mistakes-copy.pdf");
        let document = unsaved().into_iter().find(|u| u.path().as_deref() == Some(&*file)).unwrap();
        document.write_copy(&copy, Duration::from_secs(20)).unwrap();
        assert_eq!(Document::open(&copy).unwrap().page_count().unwrap(), 4);
        session.save();
        wait("saving", || !session.status().modified);
        assert_eq!(Document::open(&file).unwrap().page_count().unwrap(), 4);
    }
}
