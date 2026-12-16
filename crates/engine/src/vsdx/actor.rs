//! A Visio worker consumes the same session commands as the PDF worker. No PDF document,
//! reader pool or conversion is involved. Published snapshots never own the ZIP archive.
use super::{Change, Kind, Scene, Shape, package::Package, text::Fonts};
use crate::{
    objects::Draft,
    pages::{Layers, PageEntry, PageId, PageKey, PageTable, Thing},
    print::{PrintJob, PrintProgress, print_lists},
    safety::{Mutex, guarded},
    session::{Action, Busy, Command, Notice, Phase, Session, Shared},
};
use kokodoc_mupdf::{DisplayList, Drawing, Error, Matrix, OutlineItem, PageInfo, Rect, Result, SaveProgress};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::Receiver,
    },
    time::SystemTime,
};

#[derive(Default)]
pub(crate) struct Diagrams {
    scenes: Mutex<Vec<(PageKey, Arc<Scene>)>>,
    pending: AtomicUsize,
    preview: AtomicU64,
    added: Mutex<Option<(PageId, u32)>>,
}
impl Diagrams {
    pub fn scene(&self, key: PageKey) -> Option<Arc<Scene>> {
        self.scenes.lock().iter().find(|(k, _)| *k == key).map(|(_, s)| s.clone())
    }
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0
    }
}
impl Session {
    pub fn diagram_pending(&self) -> bool {
        self.shared().diagrams.as_ref().is_some_and(|d| d.pending() || d.preview.load(Ordering::Acquire) != 0)
    }
    pub fn is_diagram(&self) -> bool {
        self.shared().diagrams.is_some()
    }
    pub fn diagram(&self, key: PageKey) -> Option<Arc<Scene>> {
        self.shared().diagrams.as_ref()?.scene(key)
    }
    pub fn added_shape(&self) -> Option<(PageId, u32)> {
        self.shared().diagrams.as_ref()?.added.lock().take()
    }
    pub fn change_diagram(&self, page: PageId, change: Change) {
        if let Some(d) = &self.shared().diagrams {
            d.pending.fetch_add(1, Ordering::Release);
            self.shared().send(Command::Diagram(page, Box::new(change)));
        }
    }
    /// A preview has no history entry. Commit once via Change::Label or discard via finish_draft.
    pub fn preview_label(&self, page: PageId, id: u32, text: String, version: u64) {
        if let Some(d) = &self.shared().diagrams {
            d.preview.store(version, Ordering::Release);
            self.shared().send(Command::PreviewLabel(page, id, text, version));
        }
    }
    pub fn lift_shape(&self, which: Option<(PageId, u32)>) {
        if self.is_diagram() {
            self.shared().send(Command::Lift(which));
        }
    }
}
impl Change {
    pub(crate) fn action(&self) -> Action {
        match self {
            Self::Picture { replace: None, .. } => Action::AddPicture,
            Self::Picture { .. } => Action::ChangePicture,
            Self::Label { .. } | Self::Font { .. } | Self::Align { .. } => Action::EditText,
            Self::Add { kind: Kind::Text, .. } => Action::AddText,
            _ => Action::Diagram,
        }
    }
}
struct Step {
    action: Action,
    page: usize,
    key: PageKey,
    shapes: Vec<Arc<Shape>>,
}
struct Worker {
    shared: Arc<Shared>,
    package: Package,
    fonts: Fonts,
    pages: PageTable,
    scenes: Vec<Arc<Scene>>,
    history: Vec<Step>,
    position: usize,
    saved: Option<usize>,
    path: PathBuf,
    stamp: Option<(SystemTime, u64)>,
    next_id: u32,
    preview: Option<Arc<DisplayList>>,
}
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = path.metadata().ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

pub(crate) fn run(shared: Arc<Shared>, commands: &Receiver<Command>, path: PathBuf) {
    let mut w = match guarded(|| Worker::open(shared.clone(), path)) {
        Ok(w) => w,
        Err(e) => return shared.update(|s| s.phase = Phase::Failed(e.message)),
    };
    w.publish();
    while let Ok(command) = commands.recv() {
        if matches!(command, Command::Close) {
            break;
        }
        let action = command.action();
        let change = matches!(command, Command::Diagram(..));
        let preview = if let Command::PreviewLabel(_, _, _, number) = &command {
            let latest = &shared.diagrams.as_ref().unwrap().preview;
            if latest.load(Ordering::Acquire) != *number {
                continue;
            }
            Some((latest, *number))
        } else {
            None
        };
        let result = guarded(|| w.execute(command));
        if let Some((latest, number)) = preview {
            let _ = latest.compare_exchange(number, 0, Ordering::AcqRel, Ordering::Relaxed);
            shared.wake();
        }
        if change {
            shared.diagrams.as_ref().unwrap().pending.fetch_sub(1, Ordering::Release);
            shared.wake();
        }
        if let (Err(e), Some(action)) = (result, action) {
            shared.update(|s| s.busy = None);
            shared.notify(Notice::Failed(action, e.message));
        }
    }
}
impl Worker {
    fn open(shared: Arc<Shared>, path: PathBuf) -> Result<Self> {
        let mut fonts = Fonts::default();
        let stamp = stamp(&path);
        let package = Package::open(&path, &mut fonts)?;
        let scenes = package.sheets.iter().map(|s| s.original.clone()).collect::<Vec<_>>();
        let mut pages = PageTable::default();
        let mut outline = Vec::new();
        let next_id = package.highest_id.saturating_add(1);
        for (page, s) in scenes.iter().enumerate() {
            s.details();
            pages.entries.push(PageEntry::new(&PageInfo { width: s.width, height: s.height, ..Default::default() }));
            outline.push(OutlineItem { title: s.name.clone(), depth: 0, page: Some(page), y: 0., is_open: true });
        }
        shared.update(|s| {
            s.outline = Arc::new(outline);
            s.info.file_size = package.length as i64;
            s.info.object_count = scenes.iter().map(|s| s.shapes.len()).sum();
            s.signed = package.signed;
        });
        Ok(Self {
            shared,
            package,
            fonts,
            pages,
            scenes,
            path,
            stamp,
            next_id,
            preview: None,
            history: Vec::new(),
            position: 0,
            saved: Some(0),
        })
    }
    fn publish(&self) {
        let data = self.shared.diagrams.as_ref().unwrap();
        let snapshots = self.pages.entries.iter().zip(&self.scenes).map(|(e, s)| (e.key, s.clone())).collect();
        *data.scenes.lock() = snapshots;
        self.shared.update(|s| {
            s.path = Some(self.path.clone());
            s.pages = Arc::new(self.pages.clone());
            s.phase = Phase::Ready;
            s.modified = self.saved != Some(self.position);
            s.undo = self.position.checked_sub(1).map(|i| self.history[i].action);
            s.redo = self.history.get(self.position).map(|s| s.action);
            s.revision += 1;
        });
    }
    fn change(&mut self, page: PageId, change: Change) -> Result<()> {
        let i = self.pages.index_of_id(page).ok_or_else(|| Error::new("invalid Visio shape edit"))?;
        let action = change.action();
        let (scene, added) = self.scenes[i].changed(change, self.next_id, &mut self.fonts)?;
        scene.details();
        if self.saved.is_some_and(|p| p > self.position) {
            self.saved = None
        }
        self.history.truncate(self.position);
        let e = &mut self.pages.entries[i];
        self.history.push(Step { action, page: i, key: e.key, shapes: self.scenes[i].shapes.clone() });
        self.position += 1;
        e.key = PageKey::new();
        self.scenes[i] = Arc::new(scene);
        if added.is_some() {
            self.next_id = self.next_id.saturating_add(1);
        }
        self.clear_layers();
        self.publish();
        if let Some(id) = added {
            *self.shared.diagrams.as_ref().unwrap().added.lock() = Some((page, id));
        }
        Ok(())
    }
    fn travel(&mut self, redo: bool) {
        let Some(index) = (if redo { Some(self.position) } else { self.position.checked_sub(1) }) else { return };
        let Some(step) = self.history.get_mut(index) else { return };
        let s = &mut self.scenes[step.page];
        let next = Scene::new(s.name.clone(), s.width, s.height, std::mem::replace(&mut step.shapes, s.shapes.clone()));
        next.details();
        *s = Arc::new(next);
        std::mem::swap(&mut self.pages.entries[step.page].key, &mut step.key);
        self.position = if redo { index + 1 } else { index };
        self.clear_layers();
        self.publish();
    }
    fn clear_layers(&mut self) {
        if self.preview.take().is_some() {
            *self.shared.draft.lock() = None;
        }
        for e in &mut self.pages.entries {
            e.layers = None;
        }
    }
    fn lift(&mut self, which: Option<(PageId, u32)>) {
        self.clear_layers();
        if let Some((page, id)) = which
            && let Some(i) = self.pages.index_of_id(page)
            && let Some(shape) = self.scenes[i].shape(id)
        {
            let entry = &mut self.pages.entries[i];
            let area = shape.bounds.expand(2.);
            let hole = self.scenes[i].connections(id).fold(area, |r, line| r.union(&line.bounds.expand(2.)));
            entry.layers = Some(Layers {
                below: PageKey::new(),
                original: entry.key,
                hole,
                above: PageKey::new(),
                area,
                thing: Thing::Diagram(id),
                place: Matrix::IDENTITY,
            });
        }
        self.publish();
    }
    fn preview_label(&mut self, page: PageId, id: u32, text: String, number: u64) -> Result<()> {
        let bad = || Error::new("invalid Visio shape edit");
        let index = self.pages.index_of_id(page).ok_or_else(bad)?;
        let s = self.scenes[index].shape(id).ok_or_else(bad)?;
        let mut label = s.label.clone();
        label.replace(text);
        let mut draft = Draft { number, ..Draft::default() };
        let layout = label.layout(s.transform(), id, &mut self.fonts, Some(&mut draft.lines));
        let mut drawing = Drawing::new()?;
        layout.draw(&mut drawing, label.background)?;
        let above = Arc::new(drawing.finish(true)?);

        // Only the small transparent label gets a new key for each keystroke. Reuse
        // the page with the original label removed, even across many line breaks.
        let entry = self.pages.entries[index];
        let thing = Thing::DiagramLabel(id);
        let below = if s.text().is_empty() {
            entry.key
        } else {
            entry.layers.filter(|l| l.thing == thing).map(|l| l.below).unwrap_or_else(PageKey::new)
        };
        let pad = (label.font.size * 0.3).max(3.);
        let bounds = |r: Rect| {
            if r.is_empty() {
                let p = s.transform().apply(label.center);
                Rect::new(p.x - 1., p.y - 1., p.x + 1., p.y + 1.)
            } else {
                r.expand(pad)
            }
        };
        let layers = Layers {
            below,
            above: PageKey::new(),
            original: entry.key,
            thing,
            place: Matrix::IDENTITY,
            hole: bounds(s.text_bounds()),
            area: bounds(layout.bounds),
        };
        self.pages.entries[index].layers = Some(layers);
        self.preview = Some(above);
        *self.shared.draft.lock() = Some(Arc::new(draft));
        self.shared.update(|s| {
            s.pages = Arc::new(self.pages.clone());
            s.revision += 1;
        });
        Ok(())
    }
    fn list(&self, key: PageKey) {
        let list = guarded(|| {
            for (e, s) in self.pages.entries.iter().zip(&self.scenes) {
                if e.key == key {
                    return s.list(None).map(Arc::new);
                }
                if let Some(l) = e.layers
                    && let Thing::DiagramLabel(id) = l.thing
                {
                    if l.above == key {
                        return self.preview.clone().ok_or_else(|| Error::new("the page no longer exists"));
                    }
                    if l.below == key {
                        return s.draw(None, Some(id)).map(Arc::new);
                    }
                }
                if let Some(l) = e.layers
                    && let Thing::Diagram(id) = l.thing
                    && (l.above == key || l.below == key)
                {
                    return s.list(Some((id, key == l.above))).map(Arc::new);
                }
            }
            Err(Error::new("the page no longer exists"))
        });
        self.shared.renderer().finish_list(self.shared.id, key, list);
        self.shared.wake();
    }
    fn write(&mut self, path: PathBuf, action: Action) -> Result<()> {
        if path == self.path && stamp(&path) != self.stamp {
            return Err(Error::new("changed by another program"));
        }
        let progress = Arc::new(SaveProgress::default());
        self.shared.update(|s| s.busy = Some(Busy { action, progress: progress.clone(), expected: 0 }));
        self.package.save(&path, &self.scenes, &progress)?;
        self.path = path.clone();
        self.stamp = stamp(&path);
        self.saved = Some(self.position);
        self.shared.update(|s| {
            s.busy = None;
            s.modified = false;
            s.path = Some(path.clone());
        });
        self.shared.notify(Notice::Saved(path));
        Ok(())
    }
    fn print(&self, job: PrintJob) {
        let scenes = self.scenes.clone();
        let pages = self
            .pages
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| job.pages.contains(&e.id).then_some(i))
            .collect::<Vec<_>>();
        let progress = Arc::new(PrintProgress::default());
        let title = self.path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let shared = self.shared.clone();
        shared.update(|s| s.printing = Some(progress.clone()));
        std::thread::spawn(move || {
            let result = guarded(|| {
                print_lists(&pages, &title, job, &progress, |i| {
                    Ok((scenes[i].list(None)?, [scenes[i].width, scenes[i].height]))
                })
            });
            shared.update(|s| s.printing = None);
            match result {
                Ok(()) => shared.notify(Notice::Printed(pages.len())),
                Err(e) if e.message == "printing was cancelled" || e.message.ends_with("(Windows error 1223)") => {}
                Err(e) => shared.notify(Notice::Failed(Action::Print, e.message)),
            }
        });
    }
    fn execute(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Barrier(done) => done(),
            Command::Diagram(page, change) => self.change(page, *change)?,
            Command::Lift(which) => self.lift(which),
            Command::PreviewLabel(page, id, text, number) => self.preview_label(page, id, text, number)?,
            Command::FinishDraft(_) => {
                self.clear_layers();
                self.publish();
            }
            Command::List(key) => self.list(key),
            Command::Undo => self.travel(false),
            Command::Redo => self.travel(true),
            Command::Save => self.write(self.path.clone(), Action::Save)?,
            Command::SaveAs(path) => self.write(path, Action::SaveAs)?,
            Command::Rescue(path, reply) => {
                drop(reply.send(self.package.save(&path, &self.scenes, &SaveProgress::default())))
            }
            Command::Print(job) => self.print(*job),
            _ => return Err(Error::new("unsupported Visio operation")),
        }
        Ok(())
    }
}
