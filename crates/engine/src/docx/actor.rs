//! Word owns no PDF reader or PDF document. Workers only see immutable page and
//! draft snapshots, and can render, copy and search independently of XML writes.
use super::{
    Book, CaretView, Input, Movement, Paragraph,
    cursor::{Cursor, Layout, Selection},
    edit::{Change, Foreground},
    flow::{Splice, Update},
    layout::Page,
    package::Package,
    page::Omit,
};
use crate::{
    drafts::{DraftEdit, OUTDATED, PictureEdit},
    edits::Edit,
    objects::Draft,
    pages::{Layers, PageEntry, PageId, PageKey, PageTable},
    print::print_snapshot,
    safety::{Mutex, guarded},
    session::{Action, Busy, Command, Notice, Phase, Session, Shared},
};
use kokodoc_mupdf::{DisplayList, Error, OutlineItem, PageInfo, Result, SaveProgress};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    time::{Instant, SystemTime},
};

struct Overlay {
    layers: Layers,
    page: Arc<Page>,
    omit: Omit,
    above: Foreground,
}

#[derive(Default)]
pub(crate) struct Word {
    pub(super) caret: Mutex<Option<Arc<CaretView>>>,
    pages: Mutex<Arc<HashMap<PageKey, Arc<Page>>>>,
    targets: Mutex<Arc<HashMap<String, (PageId, f32)>>>,
    overlay: Mutex<Option<Arc<Overlay>>>,
    pending: AtomicUsize,
    changes: AtomicUsize,
}

fn changing(c: &Command) -> bool {
    matches!(c, Command::Edit(..) | Command::ChangeText(_) | Command::FinishDraft(true))
        || matches!(c,Command::Word(input) if input.changes())
}
impl Word {
    pub fn queued(&self, c: &Command) {
        self.pending.fetch_add(1, Ordering::Release);
        if changing(c) {
            self.changes.fetch_add(1, Ordering::Release);
        }
    }

    pub fn changing(&self) -> bool {
        self.changes.load(Ordering::Acquire) > 0
    }

    pub fn page(&self, key: PageKey) -> Option<Arc<Page>> {
        self.pages.lock().get(&key).cloned()
    }

    pub fn snapshot(&self) -> Arc<HashMap<PageKey, Arc<Page>>> {
        self.pages.lock().clone()
    }

    pub fn targets(&self) -> Arc<HashMap<String, (PageId, f32)>> {
        self.targets.lock().clone()
    }

    pub fn list(&self, key: PageKey) -> Result<Arc<DisplayList>> {
        if let Some(page) = self.page(key) {
            return page.list(&Omit::default(), false).map(Arc::new);
        }
        let layer = self.overlay.lock().clone();
        if let Some(layer) = layer {
            if key == layer.layers.above {
                return layer.above.list().map(Arc::new);
            }
            if key == layer.layers.below {
                return layer.page.list(&layer.omit, false).map(Arc::new);
            }
        }
        Err(Error::new("the page no longer exists"))
    }
}
impl Session {
    pub fn is_docx(&self) -> bool {
        self.shared().word.is_some()
    }
    pub fn is_pdf(&self) -> bool {
        !self.is_diagram() && !self.is_docx()
    }
    pub fn docx_pending(&self) -> bool {
        self.shared().word.as_ref().is_some_and(|w| w.pending.load(Ordering::Acquire) > 0)
    }
}

struct Step {
    action: Action,
    splice: Option<Splice>,
    selections: (Selection, Selection),
    before: Vec<(usize, Option<Arc<Paragraph>>)>,
    after: Vec<Arc<Paragraph>>,
    keys: Vec<(usize, PageKey)>,
}
struct Worker {
    cursor: Cursor,
    first_page: Vec<usize>,
    last_type: Option<Instant>,
    shared: Arc<Shared>,
    package: Package,
    book: Book,
    table: PageTable,
    pages: Vec<Arc<Page>>,
    history: Vec<Step>,
    position: usize,
    saved: Option<usize>,
    draft: Option<(usize, Change)>,
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
}

fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let m = path.metadata().ok()?;
    Some((m.modified().ok()?, m.len()))
}

pub(crate) fn run(shared: Arc<Shared>, commands: &Receiver<Command>, path: PathBuf) {
    let mut worker = match guarded(|| Worker::open(shared.clone(), path)) {
        Ok(w) => w,
        Err(e) => return shared.update(|s| s.phase = Phase::Failed(e.message)),
    };
    let word = shared.word.as_ref().unwrap();
    let mut queue = VecDeque::new();
    while let Some(c) = queue.pop_front().or_else(|| commands.recv().ok()) {
        if matches!(c, Command::Close) {
            break;
        }
        queue.extend(commands.try_iter());
        let action = c.action();
        let change = changing(&c);
        let draft = if let Command::Draft(_, n) = &c { Some(*n) } else { None };
        let superseded = draft.is_some() && matches!(queue.front(), Some(Command::Draft(..)));
        if !superseded && let Err(e) = guarded(|| worker.execute(c)) {
            if let Some(number) = draft {
                worker.discard();
                *shared.draft.lock() =
                    Some(Arc::new(Draft { number, problem: Some(e.message.clone()), ..Default::default() }));
            }
            shared.update(|s| s.busy = None);
            if let Some(action) = action
                && e.message != OUTDATED
            {
                shared.notify(Notice::Failed(action, e.message));
            }
        }
        if change {
            word.changes.fetch_sub(1, Ordering::Release);
        }
        word.pending.fetch_sub(1, Ordering::Release);
        if !superseded {
            shared.wake();
        }
    }
}

impl Worker {
    fn open(shared: Arc<Shared>, path: PathBuf) -> Result<Self> {
        let stamp = stamp(&path);
        let mut package = Package::open(&path)?;
        let book = Book::read(&mut package)?;
        let mut cursor = Cursor::default();
        cursor.selection = Selection::collapsed(book.edge(false));
        let mut w = Self {
            cursor,
            first_page: Vec::new(),
            last_type: None,
            shared,
            path,
            stamp,
            package,
            book,
            pages: Vec::new(),
            table: PageTable::default(),
            history: Vec::new(),
            position: 0,
            saved: Some(0),
            draft: None,
        };
        w.publish(&mut Vec::new());
        Ok(w)
    }

    fn publish(&mut self, keys: &mut Vec<(usize, PageKey)>) {
        let mut pages = Vec::new();
        let mut table = PageTable::default();
        let mut outline = Vec::new();
        let mut targets = HashMap::new();
        let mut changed = Vec::new();
        let mut old = keys.iter().copied().peekable();
        self.first_page.clear();
        self.first_page.resize(self.book.current.len(), usize::MAX);
        for (i, p) in self.book.paginate().into_iter().enumerate() {
            let previous = self.table.entries.get(i);
            let (page, entry) = if let Some(prior) = self.pages.get(i).filter(|v| v.same(&p)) {
                (prior.clone(), *previous.unwrap())
            } else {
                let mut e =
                    PageEntry::new(&PageInfo { width: p.paper.width, height: p.paper.height, ..Default::default() });
                if let Some(prev) = previous {
                    e.id = prev.id;
                    changed.push((i, prev.key));
                }
                if let Some((_, key)) = old.next_if(|(j, _)| *j == i) {
                    e.key = key
                }
                (Arc::new(p), e)
            };
            for piece in &page.pieces {
                if piece.rows.start == 0 && piece.p.id != usize::MAX {
                    self.first_page[piece.p.id] = i;
                }
                if piece.rows.start == 0
                    && let Some(anchors) = self.book.bookmarks.get(&piece.p.id)
                {
                    for anchor in anchors {
                        targets.insert(anchor.clone(), (entry.id, piece.at.y));
                    }
                }
                if piece.rows.start == 0
                    && piece.p.id != usize::MAX
                    && let Some(depth) = piece.p.format.heading
                    && !piece.p.text.is_empty()
                {
                    outline.push(OutlineItem {
                        title: piece.p.text.clone(),
                        depth,
                        page: Some(i),
                        y: piece.at.y,
                        is_open: true,
                    });
                }
            }
            pages.push(page);
            table.entries.push(entry);
        }
        for (i, e) in self.table.entries.iter().enumerate().skip(pages.len()) {
            changed.push((i, e.key));
        }
        *keys = changed;
        let snapshots = table.entries.iter().zip(&pages).map(|(e, p)| (e.key, p.clone())).collect();
        let word = self.shared.word.as_ref().unwrap();
        if *word.targets() != targets {
            *word.targets.lock() = Arc::new(targets);
            self.shared.invalidate_links();
        }
        let previous = std::mem::replace(&mut *word.pages.lock(), Arc::new(snapshots));
        drop(previous);
        self.table = table;
        self.pages = pages;
        self.publish_cursor();
        let table = Arc::new(self.table.clone());
        self.shared.update(|s| {
            s.path = Some(self.path.clone());
            s.phase = Phase::Ready;
            s.pages = table;
            s.outline = Arc::new(outline);
            s.info.file_size = self.stamp.map_or(self.package.length, |(_, n)| n) as i64;
            s.info.object_count = self.book.order.ids.len();
            s.signed = self.package.signed;
            s.modified = self.saved != Some(self.position);
            s.undo = self.position.checked_sub(1).map(|i| self.history[i].action);
            s.redo = self.history.get(self.position).map(|h| h.action);
            s.revision += 1;
        });
    }

    fn commit(&mut self, change: Change) {
        let action = change.action;
        let after = change.apply(&self.book);
        self.record(action, Update { paragraphs: after, splice: None, selection: self.cursor.selection }, false);
    }

    fn record(&mut self, action: Action, update: Update, typing: bool) {
        let Update { paragraphs: after, splice, selection } = update;
        let previous = self.last_type.take();
        if typing {
            self.last_type = Some(Instant::now());
        }
        if typing
            && previous.is_some_and(|t| t.elapsed().as_millis() < 900)
            && self.saved != Some(self.position)
            && self.position == self.history.len()
            && splice.is_none()
            && after.len() == 1
            && let Some(step) = self.history.last_mut()
            && step.splice.is_none()
            && step.after.len() == 1
            && step.after[0].id == after[0].id
            && step.selections.1 == self.cursor.selection
        {
            // Keep the original undo state for a burst of typing, never an intermediate snapshot.
            let id = after[0].id;
            let old = std::mem::replace(&mut self.book.current[id], after[0].clone());
            step.after = after;
            step.selections.1 = selection;
            self.cursor.selection = selection;
            let mut keys = Vec::new();
            self.refresh(Some(&old), &mut keys);
            let step = self.history.last_mut().unwrap();
            if keys.len() != 1 || step.keys.first().is_none_or(|k| k.0 != keys[0].0) {
                step.keys.extend(keys);
                step.keys.sort_by_key(|(i, _)| *i);
                step.keys.dedup_by_key(|(i, _)| *i);
            }
            return;
        }
        let before = after.iter().map(|p| (p.id, self.book.current.get(p.id).cloned())).collect();
        if self.saved.is_some_and(|s| s > self.position) {
            self.saved = None
        }
        self.history.truncate(self.position);
        self.history.push(Step {
            action,
            before,
            after,
            keys: vec![],
            splice,
            selections: (self.cursor.selection, selection),
        });
        self.travel(true);
    }

    fn travel(&mut self, forward: bool) {
        let Some(i) = (if forward { Some(self.position) } else { self.position.checked_sub(1) }) else { return };
        let Some(step) = self.history.get_mut(i) else { return };
        let v = &mut self.book.current;
        let old = if step.splice.is_none() && step.after.len() == 1 { v.get(step.after[0].id).cloned() } else { None };
        if forward {
            for p in &step.after {
                if p.id == v.len() {
                    v.push(p.clone())
                } else {
                    v[p.id] = p.clone();
                }
            }
            self.position = i + 1;
        } else {
            for (id, p) in step.before.iter().rev() {
                if let Some(p) = p {
                    v[*id] = p.clone();
                } else {
                    v.truncate(*id);
                }
            }
            self.position = i;
        }
        if let Some(splice) = &step.splice {
            self.book.order = Arc::new(self.book.order.apply(splice, forward, v));
        }
        if step.splice.is_some() || old.as_ref().is_some_and(|p| p.format.list != v[p.id].format.list) {
            self.book.lists.renumber(&self.book.order.ids, v);
        }
        self.cursor.selection = if forward { step.selections.1 } else { step.selections.0 };
        self.cursor.reset();
        let mut keys = std::mem::take(&mut step.keys);
        self.refresh(old.as_deref(), &mut keys);
        self.history[i].keys = keys;
    }

    fn layout(&self) -> Layout<'_> {
        Layout { book: &self.book, pages: &self.pages, first: &self.first_page }
    }

    fn publish_cursor(&self) {
        let view = self.layout().view(&self.cursor, &self.table.entries);
        *self.shared.word.as_ref().unwrap().caret.lock() = view.map(Arc::new);
    }

    /// The common case does not need pagination, a new page index or new outline.
    /// The changed paragraph still occupies exactly the same rows on one page.
    fn refresh(&mut self, old: Option<&Paragraph>, keys: &mut Vec<(usize, PageKey)>) {
        if let Some(old) = old
            && let Some(p) = self.book.current.get(old.id)
            && p.format.heading.is_none()
            && old.format.heading.is_none()
            && p.following == old.following
            && p.format.frame == old.format.frame
            && p.format.page_before == old.format.page_before
            && p.rows.len() == old.rows.len()
            && p.rows.iter().zip(&old.rows).all(|(a, b)| a.height == b.height && a.page_after == b.page_after)
            && let Some(&i) = self.first_page.get(p.id)
            && let Some(page) = self.pages.get(i)
            && page.pieces.iter().any(|piece| piece.p.id == p.id && piece.rows.end == p.rows.len())
        {
            let mut page = (**page).clone();
            for piece in page.pieces.iter_mut().filter(|v| v.p.id == p.id) {
                piece.p = p.clone();
            }
            let entry = &mut self.table.entries[i];
            let old_key = entry.key;
            entry.key = keys.iter().find(|(j, _)| *j == i).map_or_else(PageKey::new, |v| v.1);
            let page = Arc::new(page);
            self.pages[i] = page.clone();
            *keys = vec![(i, old_key)];
            let word = self.shared.word.as_ref().unwrap();
            {
                let mut all = word.pages.lock();
                let map = Arc::make_mut(&mut all);
                map.remove(&old_key);
                map.insert(entry.key, page);
            }
            self.publish_cursor();
            let pages = Arc::new(self.table.clone());
            self.shared.update(|s| {
                s.pages = pages;
                s.modified = self.saved != Some(self.position);
                s.undo = self.position.checked_sub(1).map(|i| self.history[i].action);
                s.redo = self.history.get(self.position).map(|h| h.action);
                s.revision += 1;
            });
            return;
        }
        self.publish(keys);
    }

    fn input(&mut self, input: Input) -> Result<()> {
        self.cursor.reveal =
            !matches!(input, Input::Point(..) | Input::SelectAll | Input::Copy { cut: false, .. } | Input::Format(_));
        let typing = matches!(&input, Input::Type(_));
        let s = self.cursor.selection;
        let insert = |text: &str| self.book.replace(s, text, self.cursor.style(&self.book));
        let update = match input {
            Input::Point(id, at, pick) => {
                let page = self.index(id)?;
                let layout = Layout { book: &self.book, pages: &self.pages, first: &self.first_page };
                layout.click(&mut self.cursor, page, at, pick);
                None
            }
            Input::Move { by, forward, extend } => {
                let layout = Layout { book: &self.book, pages: &self.pages, first: &self.first_page };
                if by == Movement::Cell && self.book.at(s.head.index).scope == 0 {
                    if forward { insert("\t")? } else { None }
                } else {
                    layout.navigate(&mut self.cursor, by, forward, extend);
                    None
                }
            }
            Input::SelectAll => {
                self.cursor.reset();
                self.cursor.selection =
                    Selection { anchor: self.book.edge(false), head: self.book.edge(true), trailing: false };
                None
            }
            Input::Copy { cut, done } => {
                if s.marked() {
                    done(self.book.selected_text(s));
                    if cut { insert("")? } else { None }
                } else {
                    None
                }
            }
            Input::Type(text) | Input::Paste(text) => insert(&text.replace("\r\n", "\r").replace('\n', "\r"))?,
            Input::Paragraph => insert("\r")?,
            Input::LineBreak => insert("\n")?,
            Input::PageBreak => insert("\x0c")?,
            Input::Delete { word, forward } => self.book.erase(&self.cursor, forward, word)?,
            Input::Format(change) => self.book.format(&mut self.cursor, change)?,
        };
        if let Some(update) = update {
            self.record(Action::EditText, update, typing);
        } else {
            self.publish_cursor()
        }
        Ok(())
    }

    fn index(&self, id: PageId) -> Result<usize> {
        self.table.index_of_id(id).ok_or_else(|| Error::new(OUTDATED))
    }

    fn preview(&mut self, edit: DraftEdit, number: u64) -> Result<()> {
        let i = self.index(match &edit {
            DraftEdit::Text(e) => e.page,
            DraftEdit::Picture { page, .. } => *page,
        })?;
        let page = &self.pages[i];
        let entry = self.table.entries[i];
        let mut change = match edit {
            DraftEdit::Text(e) => self.book.text(page, entry.key, &e, true)?,
            DraftEdit::Picture { key, picture, matrix, .. } => {
                self.book.picture(page, entry.key, PictureEdit::Place { key, picture, matrix }, true)?
            }
        };
        let mut preview = change.preview.take().unwrap();
        preview.draft.number = number;
        let below = if preview.omit.rows.is_empty() && preview.omit.picture.is_none() {
            entry.key
        } else {
            entry.layers.filter(|l| l.thing == preview.thing).map_or_else(PageKey::new, |l| l.below)
        };
        let layers = Layers {
            below,
            above: PageKey::new(),
            original: entry.key,
            hole: preview.hole,
            area: preview.area,
            thing: preview.thing,
            place: preview.place,
        };
        let overlay = Overlay { layers, page: page.clone(), omit: preview.omit, above: preview.above };
        *self.shared.word.as_ref().unwrap().overlay.lock() = Some(Arc::new(overlay));
        *self.shared.draft.lock() = Some(Arc::new(preview.draft));
        self.table.entries[i].layers = Some(layers);
        self.draft = Some((i, change));
        self.publish_layers();
        Ok(())
    }

    fn publish_layers(&self) {
        let pages = Arc::new(self.table.clone());
        self.shared.update(|s| {
            s.pages = pages;
            s.revision += 1;
        });
    }
    fn finish(&mut self, keep: bool) {
        *self.shared.draft.lock() = None;
        if let Some((i, change)) = self.draft.take() {
            *self.shared.word.as_ref().unwrap().overlay.lock() = None;
            self.table.entries[i].layers = None;
            if keep { self.commit(change) } else { self.publish_layers() }
        }
    }
    fn discard(&mut self) {
        self.finish(false);
    }

    fn save(&mut self, path: PathBuf, action: Action) -> Result<()> {
        if path == self.path && stamp(&path) != self.stamp {
            return Err(Error::new("changed by another program"));
        }
        let progress = Arc::new(SaveProgress::default());
        self.shared
            .update(|s| s.busy = Some(Busy { action, progress: progress.clone(), expected: self.package.length }));
        self.package.save(&path, &self.book, &progress)?;
        self.path = path.clone();
        self.stamp = stamp(&path);
        self.saved = Some(self.position);
        self.shared.update(|s| {
            s.path = Some(path.clone());
            s.modified = false;
            s.busy = None;
            if let Some((_, len)) = self.stamp {
                s.info.file_size = len as i64;
            }
        });
        self.shared.notify(Notice::Saved(path));
        Ok(())
    }

    fn execute(&mut self, c: Command) -> Result<()> {
        if matches!(c, Command::Undo | Command::Redo) {
            self.cursor.reveal = true;
        }
        if !matches!(&c, Command::Word(Input::Type(_)) | Command::Barrier(_)) {
            self.last_type = None;
        }
        match c {
            Command::Barrier(done) => {
                done();
                return Ok(());
            }
            Command::Draft(edit, number) => return self.preview(edit, number),
            Command::FinishDraft(keep) => {
                self.finish(keep);
                return Ok(());
            }
            _ => self.finish(true),
        }
        match c {
            Command::Word(input) => self.input(input)?,
            Command::ChangeText(e) => {
                let i = self.index(e.page)?;
                let change = self.book.text(&self.pages[i], self.table.entries[i].key, &e, false)?;
                self.commit(change);
            }
            Command::Edit(Edit::Picture(page, edit)) => {
                let i = self.index(page)?;
                let change = self.book.picture(&self.pages[i], self.table.entries[i].key, edit, false)?;
                let added = change.action == Action::AddPicture;
                self.commit(change);
                if added {
                    self.shared.notify(Notice::PictureAdded(page))
                }
            }
            Command::Undo => self.travel(false),
            Command::Redo => self.travel(true),
            Command::Save => self.save(self.path.clone(), Action::Save)?,
            Command::SaveAs(path) => self.save(path, Action::SaveAs)?,
            Command::Rescue(path, reply) => {
                drop(reply.send(self.package.save(&path, &self.book, &SaveProgress::default())))
            }
            Command::Print(job) => {
                let pages = self.pages.clone();
                print_snapshot(&self.shared, &self.table, &self.path, *job, move |i| {
                    let p = &pages[i];
                    Ok((p.list(&Omit::default(), false)?, [p.paper.width, p.paper.height]))
                });
            }
            _ => return Err(Error::new("unsupported Word operation")),
        }
        Ok(())
    }
}
