//! Background rendering.
//!
//! The user interface describes what it would like to see as a list of jobs in order of importance, and
//! replaces this list whenever the view changes. Worker threads take jobs from the front; jobs that are no
//! longer wanted are dropped or cancelled in the middle. Finished pictures are collected by the interface.
//!
//! Drawing a page has two steps: interpreting it into a display list (once per page, needs a document) and
//! rasterising parts of the list (any thread, any number of times). Lists are cached by [`PageKey`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar};

use kokodoc_mupdf::{Cookie, DisplayList, LIST_ANNOTS, LIST_WIDGETS, ListStats, Matrix};

use crate::limits::limits;
use crate::pages::PageKey;
use crate::safety::{self, Mutex, guarded};
use crate::session::{Command, Shared};

/// A rectangle of a page at a certain scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileId {
    pub page: PageKey,
    /// Pixels per point, as bits: scales are compared exactly.
    scale: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl TileId {
    pub fn new(page: PageKey, scale: f32, x: i32, y: i32, width: u32, height: u32) -> Self {
        Self { page, scale: scale.to_bits(), x, y, width, height }
    }
    pub fn scale(&self) -> f32 {
        f32::from_bits(self.scale)
    }
    /// The same rectangle of another page.
    pub fn on(self, page: PageKey) -> Self {
        Self { page, ..self }
    }
}

pub struct Tile {
    pub id: TileId,
    /// Opaque RGBA for pages, transparent and premultiplied for what lies above a page.
    pub rgba: Vec<u8>,
    pub stats: ListStats,
}

/// How the parts of a page are best divided between threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageWeight {
    /// Text and a few lines: fast in any way.
    Light,
    /// Large pictures: decoding dominates and must happen once, so one thread at a time.
    Images,
    /// Very many lines, texts or small pictures: small tiles drawn by many threads.
    Vector,
}

impl PageWeight {
    pub fn of(stats: &ListStats) -> Self {
        if stats.paths + stats.texts + stats.images * 10 + stats.shades * 50 > 15_000 {
            Self::Vector
        } else if stats.largest_image > 1_500_000 {
            Self::Images
        } else {
            Self::Light
        }
    }
}

enum ListState {
    /// Somebody is interpreting the page.
    Building,
    Ready(Arc<DisplayList>),
    /// The reason is in [`State::failures`].
    Failed,
}

#[derive(Default)]
struct Lists {
    map: HashMap<PageKey, ListState>,
    /// Ready lists, least recently used first.
    order: VecDeque<PageKey>,
    memory: u64,
}

impl Lists {
    fn touch(&mut self, key: PageKey) {
        if let Some(at) = self.order.iter().position(|k| *k == key) {
            self.order.remove(at);
            self.order.push_back(key);
        }
    }

    fn insert(&mut self, key: PageKey, list: kokodoc_mupdf::Result<Arc<DisplayList>>) {
        self.forget(key);
        let state = match list {
            Ok(list) => {
                self.memory += list.stats().memory;
                self.order.push_back(key);
                ListState::Ready(list)
            }
            Err(_) => ListState::Failed,
        };
        self.map.insert(key, state);
        while self.memory > limits().lists && self.order.len() > 1 {
            let oldest = self.order[0];
            self.forget(oldest);
        }
    }

    fn forget(&mut self, key: PageKey) {
        if let Some(ListState::Ready(list)) = self.map.remove(&key) {
            self.memory -= list.stats().memory;
            self.order.retain(|k| *k != key);
        }
    }
}

struct Running {
    window: u64,
    doc: u64,
    id: TileId,
    cookie: Arc<Cookie>,
}

struct View {
    window: u64,
    shared: Arc<Shared>,
    wanted: VecDeque<TileId>,
}

#[derive(Default)]
struct State {
    /// One visible document per window. Take turns even when one view is scrolling continuously.
    views: VecDeque<View>,
    running: Vec<Running>,
    lists: HashMap<u64, Lists>,
    results: Vec<Tile>,
    /// Pages that cannot be drawn, with the reason.
    failures: HashMap<PageKey, String>,
    /// Long tasks of any document, started only when there is nothing to draw.
    background: VecDeque<Box<dyn FnOnce() + Send>>,
    background_running: usize,
    stop: bool,
}

struct Queue {
    state: Mutex<State>,
    changed: Condvar,
    threads: usize,
    wake: Box<dyn Fn(&Shared) + Send + Sync>,
}

/// The worker threads, shared by all open documents.
#[derive(Clone)]
pub struct Renderer {
    queue: Arc<Queue>,
}

impl Renderer {
    /// `wake` is called from worker threads when there is something new to show.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start(move |_| wake())
    }

    /// Wake only the window that currently owns the document.
    pub fn for_windows() -> Self {
        Self::start(Shared::wake)
    }

    fn start(wake: impl Fn(&Shared) + Send + Sync + 'static) -> Self {
        kokodoc_mupdf::set_store_limit(limits().store);
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        // Leave room for the interface and the document thread.
        let threads = cores.saturating_sub(2).clamp(2, 12);
        let queue = Arc::new(Queue {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            threads,
            wake: Box::new(wake),
        });
        for i in 0..threads {
            let queue = queue.clone();
            std::thread::Builder::new()
                .name(format!("render-{i}"))
                .stack_size(8 << 20)
                .spawn(move || worker(&queue))
                .expect("cannot start a thread");
        }
        Self { queue }
    }

    pub fn threads(&self) -> usize {
        self.queue.threads
    }

    /// How many background tasks run at the same time.
    pub fn background_threads(&self) -> usize {
        background_threads(self.queue.threads)
    }

    /// Replaces the list of wanted pictures, most important first.
    pub fn set_wanted(&self, shared: &Arc<Shared>, tiles: Vec<TileId>) {
        self.set_wanted_in(0, shared, tiles);
    }

    /// A tab may have moved. Keep jobs that are still useful and route them to the new window.
    pub fn set_wanted_in(&self, window: u64, shared: &Arc<Shared>, tiles: Vec<TileId>) {
        let mut state = self.queue.state.lock();
        state.views.retain(|v| v.window != window && v.shared.id != shared.id);
        let ids: HashSet<TileId> = tiles.iter().copied().collect();
        let mut busy = HashSet::new();
        for running in &mut state.running {
            if running.doc == shared.id && ids.contains(&running.id) && !running.cookie.is_cancelled() {
                running.window = window;
                busy.insert(running.id);
            } else if running.window == window || running.doc == shared.id {
                running.cookie.cancel();
            }
        }
        let wanted: VecDeque<_> = tiles.into_iter().filter(|id| !busy.contains(id)).collect();
        if wanted.is_empty() {
            return;
        }
        state.views.push_back(View { window, shared: shared.clone(), wanted });
        drop(state);
        self.queue.changed.notify_all();
    }

    /// The window was closed or now shows the start page.
    pub fn clear_window(&self, window: u64) {
        let mut state = self.queue.state.lock();
        state.views.retain(|v| v.window != window);
        for running in &state.running {
            if running.window == window {
                running.cookie.cancel();
            }
        }
    }

    /// Pictures finished since the last call.
    pub fn take_results(&self) -> Vec<Tile> {
        std::mem::take(&mut self.queue.state.lock().results)
    }

    /// Why a page cannot be drawn.
    pub fn failure(&self, page: PageKey) -> Option<String> {
        self.queue.state.lock().failures.get(&page).cloned()
    }

    /// Nothing is being drawn and nothing is waiting.
    pub fn is_idle(&self) -> bool {
        let state = self.queue.state.lock();
        state.views.is_empty() && state.running.is_empty()
    }

    /// Runs a task when no drawing is needed. Tasks have to be short (a few pages): while they run, the
    /// thread is not available for drawing.
    pub fn spawn_background(&self, task: impl FnOnce() + Send + 'static) {
        self.queue.state.lock().background.push_back(Box::new(task));
        self.queue.changed.notify_one();
    }

    /// Called by the document thread: the list of a page with unsaved changes is ready.
    pub(crate) fn finish_list(&self, doc: u64, page: PageKey, list: kokodoc_mupdf::Result<Arc<DisplayList>>) {
        let mut state = self.queue.state.lock();
        if let Err(e) = &list {
            state.failures.insert(page, e.message.clone());
        }
        if let Some(lists) = state.lists.get_mut(&doc) {
            lists.insert(page, list);
        }
        drop(state);
        self.queue.changed.notify_all();
    }

    /// The display list of a page if it happens to be cached.
    pub fn cached_list(&self, doc: u64, page: PageKey) -> Option<Arc<DisplayList>> {
        let state = self.queue.state.lock();
        match state.lists.get(&doc)?.map.get(&page)? {
            ListState::Ready(list) => Some(list.clone()),
            _ => None,
        }
    }

    /// Frees everything that belongs to a closed document.
    pub fn forget_document(&self, doc: u64) {
        let mut state = self.queue.state.lock();
        state.lists.remove(&doc);
        state.views.retain(|v| v.shared.id != doc);
        for running in &state.running {
            if running.doc == doc {
                running.cookie.cancel();
            }
        }
    }

    pub fn shutdown(&self) {
        let mut state = self.queue.state.lock();
        state.stop = true;
        for running in &state.running {
            running.cookie.cancel();
        }
        drop(state);
        self.queue.changed.notify_all();
    }
}

/// One thread always remains for drawing.
fn background_threads(threads: usize) -> usize {
    (threads - 1).max(1)
}

enum Work {
    Draw(Arc<Shared>, Arc<DisplayList>, TileId, Arc<Cookie>),
    Interpret(Arc<Shared>, PageKey),
    Background(Box<dyn FnOnce() + Send>),
}

/// Takes the most important job that can be done right now.
fn pick(state: &mut State, threads: usize) -> Option<Work> {
    for _ in 0..state.views.len() {
        let mut view = state.views.pop_front()?;
        let work = pick_tile(state, &mut view, threads);
        if !view.wanted.is_empty() {
            state.views.push_back(view);
        }
        if work.is_some() {
            return work;
        }
    }
    if state.background_running < background_threads(threads) {
        let task = state.background.pop_front()?;
        state.background_running += 1;
        return Some(Work::Background(task));
    }
    None
}

fn pick_tile(state: &mut State, view: &mut View, threads: usize) -> Option<Work> {
    let shared = &view.shared;
    let lists = state.lists.entry(shared.id).or_default();
    let mut building = 0;
    let mut i = 0;
    while i < view.wanted.len() {
        let id = view.wanted[i];
        match lists.map.get(&id.page) {
            Some(ListState::Ready(list)) => {
                // Several threads decoding the same large picture would only waste time and memory.
                let shares_images = PageWeight::of(list.stats()) == PageWeight::Images;
                if shares_images && state.running.iter().any(|r| r.id.page == id.page) {
                    i += 1;
                    continue;
                }
                let list = list.clone();
                lists.touch(id.page);
                view.wanted.remove(i);
                let cookie = Arc::new(Cookie::default());
                state.running.push(Running { window: view.window, doc: shared.id, id, cookie: cookie.clone() });
                return Some(Work::Draw(shared.clone(), list, id, cookie));
            }
            Some(ListState::Building) => {
                building += 1;
                i += 1;
            }
            Some(ListState::Failed) => {
                view.wanted.remove(i);
            }
            // Keep one thread free for drawing finished pages while others are interpreted.
            None if building < threads => {
                lists.map.insert(id.page, ListState::Building);
                return Some(Work::Interpret(shared.clone(), id.page));
            }
            None => i += 1,
        }
    }
    None
}

fn worker(queue: &Queue) {
    let mut state = queue.state.lock();
    loop {
        if state.stop {
            return;
        }
        let Some(work) = pick(&mut state, queue.threads) else {
            state = safety::wait(&queue.changed, state);
            continue;
        };
        drop(state);
        match work {
            Work::Draw(shared, list, id, cookie) => {
                let mut rgba = vec![0u8; id.width as usize * id.height as usize * 4];
                let matrix = Matrix::scale(id.scale(), id.scale());
                let (width, height) = (id.width as usize, id.height as usize);
                let drawn = guarded(|| list.render(&matrix, id.x, id.y, width, height, &mut rgba, Some(&cookie)));
                state = queue.state.lock();
                state.running.retain(|r| !Arc::ptr_eq(&r.cookie, &cookie));
                if !cookie.is_cancelled() {
                    if let Err(e) = drawn {
                        // Show what could be drawn; the reason is available to the interface.
                        state.failures.insert(id.page, e.message);
                    }
                    state.results.push(Tile { id, rgba, stats: *list.stats() });
                }
                drop(state);
                (queue.wake)(&shared);
                // Another tile of the same page may have waited for this one.
                queue.changed.notify_all();
            }
            Work::Interpret(shared, page) => {
                if let Some(word) = &shared.word {
                    shared.renderer().finish_list(shared.id, page, guarded(|| word.list(page)));
                    (queue.wake)(&shared);
                    state = queue.state.lock();
                    continue;
                }
                let list = shared.page_source(page).and_then(|source| {
                    let flags = LIST_ANNOTS | LIST_WIDGETS;
                    shared.readers.with(source.file, |doc| doc.page_list(source.index as usize, flags, None))
                });
                match list {
                    Some(Ok(list)) => {
                        if let Some(lists) = queue.state.lock().lists.get_mut(&shared.id) {
                            lists.insert(page, Ok(Arc::new(list)));
                        }
                    }
                    // Only the document thread knows pages with unsaved changes; it calls finish_list(). It
                    // also has the last word about pages that cannot be read.
                    _ => shared.send(Command::List(page)),
                }
                (queue.wake)(&shared);
                queue.changed.notify_all();
            }
            Work::Background(task) => {
                let _ = guarded(|| {
                    task();
                    Ok(())
                });
                queue.state.lock().background_running -= 1;
                queue.changed.notify_all();
            }
        }
        state = queue.state.lock();
    }
}
