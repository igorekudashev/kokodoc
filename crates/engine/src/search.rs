//! Text search in the whole document.
//!
//! Pages are read by several workers at once, starting with the page on screen. The text of visited pages
//! stays in memory in compact form, so the next query needs no reading at all.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kokodoc_mupdf::{Document, PageText, Quad};

use crate::pages::{PageKey, PageTable};
use crate::safety::Mutex;
use crate::session::{Session, Shared};

/// Searching stops after this many results.
pub const MAX_HITS: usize = 20_000;
/// Memory for the text of visited pages.
const TEXT_BUDGET: usize = 256 << 20;
/// Characters shown around a result.
const CONTEXT: usize = 40;

/// Makes characters comparable: case, ё/е and typographic variants do not matter.
fn fold(c: char) -> char {
    match c {
        'Ё' | 'ё' => 'е',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '«' | '»' | '“' | '”' | '„' => '"',
        '’' | '‘' => '\'',
        c if c.is_whitespace() => ' ',
        c if c.is_ascii() => c.to_ascii_lowercase(),
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

fn is_ignored(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{feff}')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    chars: Vec<char>,
}

impl Query {
    /// `None` when there is nothing to look for.
    pub fn new(text: &str) -> Option<Self> {
        let mut chars: Vec<char> = Vec::new();
        for c in text.trim().chars().filter(|c| !is_ignored(*c)).map(fold) {
            if c != ' ' || chars.last() != Some(&' ') {
                chars.push(c);
            }
        }
        (!chars.is_empty()).then_some(Self { chars })
    }

    /// End of a match that starts at `from`.
    fn match_at(&self, text: &[char], from: usize) -> Option<usize> {
        let mut at = from;
        for (n, &wanted) in self.chars.iter().enumerate() {
            loop {
                let c = *text.get(at)?;
                // A word split between two lines still is one word.
                let split = n > 0 && fold(c) == '-' && wanted != '-' && text.get(at + 1) == Some(&'\n');
                if split {
                    at += 2;
                } else if n > 0 && is_ignored(c) {
                    at += 1;
                } else {
                    break;
                }
            }
            if fold(text[at]) != wanted {
                return None;
            }
            at += 1;
            if wanted == ' ' {
                while text.get(at).is_some_and(|c| c.is_whitespace()) {
                    at += 1;
                }
            }
        }
        Some(at)
    }

    /// All matches as ranges of character positions.
    pub fn find(&self, text: &[char]) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        let mut at = 0;
        while at < text.len() {
            match self.match_at(text, at) {
                Some(end) => {
                    found.push(at..end);
                    at = end.max(at + 1);
                }
                None => at += 1,
            }
        }
        found
    }

    /// Shapes of all matches on a page, in the same order as [`Hit::number`].
    pub fn locate(&self, page: &PageText) -> Vec<Vec<Quad>> {
        let (text, origin) = flatten(page);
        self.find(&text)
            .into_iter()
            .map(|range| {
                let mut quads: Vec<Quad> = Vec::new();
                let mut last_line = usize::MAX;
                for &(line, char) in origin[range].iter().flatten() {
                    let quad = page.chars[char].quad;
                    match quads.last_mut() {
                        Some(q) if line == last_line => {
                            q.ur = quad.ur;
                            q.lr = quad.lr;
                        }
                        _ => quads.push(quad),
                    }
                    last_line = line;
                }
                quads
            })
            .collect()
    }
}

/// Page text with line breaks; every character knows its line and index, line breaks have none.
fn flatten(page: &PageText) -> (Vec<char>, Vec<Option<(usize, usize)>>) {
    let mut text = Vec::with_capacity(page.chars.len() + page.lines.len());
    let mut origin = Vec::with_capacity(text.capacity());
    for (number, line) in page.lines.iter().enumerate() {
        let range = line.first..line.first + line.count;
        text.extend(page.chars[range.clone()].iter().map(|c| c.c));
        origin.extend(range.map(|index| Some((number, index))));
        text.push('\n');
        origin.push(None);
    }
    (text, origin)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub key: PageKey,
    /// Number of the match on its page.
    pub number: usize,
    /// The line of text around the match, split into three parts.
    pub before: String,
    pub found: String,
    pub after: String,
}

/// Identifies a result: page index and number of the match on this page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub page: usize,
    pub number: usize,
}

/// Text of visited pages.
#[derive(Default)]
pub struct TextIndex {
    pages: HashMap<PageKey, Arc<str>>,
    bytes: usize,
}

impl TextIndex {
    fn get(&self, key: PageKey) -> Option<Arc<str>> {
        self.pages.get(&key).cloned()
    }

    /// The page looks different now but still says the same, because it was only turned.
    pub(crate) fn copy(&mut self, from: PageKey, to: PageKey) {
        if let Some(text) = self.get(from) {
            self.pages.insert(to, text);
        }
    }

    fn insert(&mut self, key: PageKey, text: Arc<str>) {
        if self.bytes + text.len() <= TEXT_BUDGET {
            self.bytes += text.len();
            if let Some(old) = self.pages.insert(key, text) {
                self.bytes -= old.len();
            }
        }
    }
}

type DiagramMarks = Mutex<HashMap<PageKey, Arc<Vec<Vec<Quad>>>>>;
/// A running or finished search.
pub struct Search {
    pub query: Query,
    pages: Arc<PageTable>,
    /// Pages that the document thread searches.
    changed: HashSet<usize>,
    /// Position in the search order of the next chunk of pages.
    next: AtomicUsize,
    /// The page that is searched first; the pages before it come after the last one.
    start: usize,
    progress: Mutex<Progress>,
    count: AtomicUsize,
    stopped: AtomicBool,
    /// Results by page index.
    hits: Mutex<BTreeMap<usize, Vec<Hit>>>,
    last_wake: Mutex<Instant>,
    /// A diagram may have hundreds of thousands of characters on one page. Compute all
    /// hit rectangles once on a worker and share them with the view.
    diagram_marks: Option<DiagramMarks>,
}

/// Pages per task: about ten milliseconds of work.
const CHUNK: usize = 8;

/// Several workers search at once, so pages are not finished in order.
struct Progress {
    /// By position in the search order.
    searched: Vec<bool>,
    done: usize,
    /// All pages before this position are done.
    certain: usize,
}

impl Progress {
    fn new(pages: usize) -> Self {
        Self { searched: vec![false; pages], done: 0, certain: 0 }
    }

    fn finish(&mut self, position: usize) {
        if !std::mem::replace(&mut self.searched[position], true) {
            self.done += 1;
        }
        while self.searched.get(self.certain) == Some(&true) {
            self.certain += 1;
        }
    }
}

impl Search {
    pub fn locations(&self, key: PageKey, text: &PageText) -> Arc<Vec<Vec<Quad>>> {
        match &self.diagram_marks {
            Some(marks) => marks.lock().get(&key).cloned().unwrap_or_default(),
            None => Arc::new(self.query.locate(text)),
        }
    }

    pub fn hit_count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    /// Searched and total number of pages.
    pub fn progress(&self) -> (usize, usize) {
        (self.progress.lock().done, self.pages.len())
    }

    pub fn is_finished(&self) -> bool {
        let (done, total) = self.progress();
        done >= total || self.stopped.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// The result at a position in the list of all results.
    pub fn place(&self, mut position: usize) -> Option<Place> {
        for (&page, hits) in self.hits.lock().iter() {
            if position < hits.len() {
                return Some(Place { page, number: position });
            }
            position -= hits.len();
        }
        None
    }

    /// Position of a result in the list. It grows while earlier pages are still being searched.
    pub fn position(&self, place: Place) -> usize {
        let hits = self.hits.lock();
        hits.range(..place.page).map(|(_, h)| h.len()).sum::<usize>() + place.number
    }

    /// The closest result after the place where the search began, once it is certain that there is no closer one.
    pub fn nearest(&self) -> Option<Place> {
        let certain = if self.is_finished() { self.pages.len() } else { self.progress.lock().certain };
        let end = self.start + certain;
        let hits = self.hits.lock();
        let mut found = hits.range(self.start..end.min(self.pages.len())).next();
        if found.is_none() && end > self.pages.len() {
            found = hits.range(..end - self.pages.len()).next();
        }
        found.map(|(&page, _)| Place { page, number: 0 })
    }

    /// Key of the page a result is on.
    pub fn key(&self, place: Place) -> Option<PageKey> {
        self.hits.lock().get(&place.page)?.get(place.number).map(|h| h.key)
    }

    /// Results for a part of the list, for showing them on screen.
    pub fn slice(&self, range: Range<usize>) -> Vec<(usize, Hit)> {
        let hits = self.hits.lock();
        let all = hits.iter().flat_map(|(page, list)| list.iter().map(move |h| (*page, h)));
        all.skip(range.start).take(range.len()).map(|(page, h)| (page, h.clone())).collect()
    }

    fn examine(&self, page: usize, text: &str) {
        let chars: Vec<char> = text.chars().collect();
        let found = self.query.find(&chars);
        if found.is_empty() {
            return;
        }
        let key = self.pages.entries[page].key;
        let hits: Vec<Hit> = found
            .into_iter()
            .enumerate()
            .map(|(number, range)| {
                let clean = |part: &[char]| part.iter().map(|c| if c.is_whitespace() { ' ' } else { *c }).collect();
                let start = range.start.saturating_sub(CONTEXT);
                let end = (range.end + CONTEXT).min(chars.len());
                Hit {
                    key,
                    number,
                    before: clean(&chars[start..range.start]),
                    found: clean(&chars[range.clone()]),
                    after: clean(&chars[range.end..end]),
                }
            })
            .collect();
        let count = self.count.fetch_add(hits.len(), Ordering::Relaxed) + hits.len();
        self.hits.lock().insert(page, hits);
        if count >= MAX_HITS {
            self.stop();
        }
    }

    fn read(&self, shared: &Shared, page: usize, doc: &Document, index: usize) {
        let key = self.pages.entries[page].key;
        let text: String = flatten(&doc.page_text(index, None).unwrap_or_default()).0.into_iter().collect();
        self.examine(page, &text);
        shared.text_index.lock().insert(key, text.into());
    }

    fn finish_pages(&self, shared: &Shared, pages: impl Iterator<Item = usize>) {
        let total = self.pages.len();
        let mut progress = self.progress.lock();
        pages.for_each(|page| progress.finish((page + total - self.start) % total));
        drop(progress);
        let mut last = self.last_wake.lock();
        if last.elapsed() > Duration::from_millis(60) || self.is_finished() {
            *last = Instant::now();
            drop(last);
            shared.wake();
        }
    }

    /// Searches the next chunk of pages and queues itself again, so that drawing can come in between.
    fn work(self: Arc<Self>, shared: Arc<Shared>) {
        let total = self.pages.len();
        let from = self.next.fetch_add(CHUNK, Ordering::Relaxed);
        if from >= total || self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let chunk: Vec<usize> = (from..(from + CHUNK).min(total)).map(|i| (self.start + i) % total).collect();
        if let Some(word) = &shared.word {
            for &page in &chunk {
                let key = self.pages.entries[page].key;
                let cached = shared.text_index.lock().get(key);
                if let Some(text) = cached {
                    self.examine(page, &text);
                } else if let Some(p) = word.page(key) {
                    let text = p.plain();
                    self.examine(page, &text);
                    shared.text_index.lock().insert(key, text.into());
                }
            }
            self.finish_pages(&shared, chunk.into_iter());
            let renderer = shared.renderer().clone();
            renderer.spawn_background(move || self.work(shared));
            return;
        }
        let mut unread = Vec::new();
        let mut finished = Vec::new();
        for &page in chunk.iter().filter(|page| !self.changed.contains(page)) {
            let entry = &self.pages.entries[page];
            let known = shared.text_index.lock().get(entry.key);
            match (known, entry.source) {
                (None, Some(source)) => unread.push((page, source)),
                (known, _) => {
                    self.examine(page, &known.unwrap_or_default());
                    finished.push(page);
                }
            }
        }
        let left = shared.read_sources(&unread, |doc, index, page| {
            if !self.stopped.load(Ordering::Relaxed) {
                self.read(&shared, page, doc, index);
            }
        });
        finished.extend(unread.iter().map(|(page, _)| *page).filter(|page| !left.contains(page)));
        self.finish_pages(&shared, finished.into_iter());
        self.clone().read_changed(&shared, left);
        let renderer = shared.renderer().clone();
        renderer.spawn_background(move || self.work(shared));
    }
}

impl Search {
    /// Searches pages that only the document thread can read.
    fn read_changed(self: Arc<Self>, shared: &Arc<Shared>, pages: Vec<usize>) {
        let pages = pages.into_iter().map(|page| (page, self.pages.entries[page].key)).collect();
        let for_task = shared.clone();
        shared.read_changed(pages, move |found, page| {
            if let Some((doc, index)) = found.filter(|_| !self.stopped.load(Ordering::Relaxed)) {
                self.read(&for_task, page, doc, index);
            }
            self.finish_pages(&for_task, std::iter::once(page));
        });
    }
}

impl Session {
    /// Starts searching; `from` is the page whose results should appear first.
    pub fn search(&self, query: Query, from: usize) -> Arc<Search> {
        let shared = self.shared();
        let pages = shared.status().pages;
        let is_known = |key| shared.text_index.lock().get(key).is_some();
        let changed: Vec<usize> = pages
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| shared.word.is_none() && e.source.is_none() && !is_known(e.key))
            .map(|(i, _)| i)
            .collect();
        let search = Arc::new(Search {
            query,
            start: from.min(pages.len().saturating_sub(1)),
            next: AtomicUsize::new(0),
            progress: Mutex::new(Progress::new(pages.len())),
            count: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            hits: Mutex::default(),
            last_wake: Mutex::new(Instant::now()),
            diagram_marks: shared.diagrams.as_ref().map(|_| Mutex::default()),
            changed: changed.iter().copied().collect(),
            pages,
        });
        if let Some(diagrams) = &shared.diagrams {
            for (page, entry) in search.pages.entries.iter().enumerate() {
                let scene = diagrams.scene(entry.key);
                let (shared, task) = (shared.clone(), search.clone());
                self.shared().renderer().spawn_background(move || {
                    if let Some(scene) = scene.filter(|_| !task.stopped.load(Ordering::Relaxed)) {
                        let details = scene.details();
                        let text = flatten(&details.text).0.into_iter().collect::<String>();
                        let key = task.pages.entries[page].key;
                        let marks = Arc::new(task.query.locate(&details.text));
                        task.diagram_marks.as_ref().unwrap().lock().insert(key, marks);
                        task.examine(page, &text);
                    }
                    task.finish_pages(&shared, std::iter::once(page));
                });
            }
            return search;
        }
        search.clone().read_changed(shared, changed);
        let threads = if self.is_docx() { shared.renderer().background_threads() } else { shared.reading_threads() };
        for _ in 0..threads {
            let (search, shared) = (search.clone(), shared.clone());
            self.shared().renderer().spawn_background(move || search.work(shared));
        }
        search
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(text: &str, query: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        Query::new(query).unwrap().find(&chars).into_iter().map(|r| chars[r].iter().collect()).collect()
    }

    #[test]
    fn case_and_variants_do_not_matter() {
        assert_eq!(find("Ещё ЕЩЕ ежик", "еще"), ["Ещё", "ЕЩЕ"]);
        assert_eq!(find("цена — 5 «штук»", "- 5 \"шт"), ["— 5 «шт"]);
        assert_eq!(find("aaaa", "aa"), ["aa", "aa"]);
        assert!(Query::new("  \u{ad} ").is_none());
    }

    #[test]
    fn only_an_unbroken_row_of_pages_is_certain() {
        let mut progress = Progress::new(5);
        let mut finish = |position| {
            progress.finish(position);
            (progress.done, progress.certain)
        };
        assert_eq!(finish(1), (1, 0));
        assert_eq!(finish(3), (2, 0));
        assert_eq!(finish(0), (3, 2));
        assert_eq!(finish(0), (3, 2));
        assert_eq!(finish(2), (4, 4));
        assert_eq!(finish(4), (5, 5));
    }

    #[test]
    fn line_breaks_are_bridged() {
        assert_eq!(find("новая про-\nграмма работает", "программа"), ["про-\nграмма"]);
        assert_eq!(find("две\nстроки  текста", "две строки текста"), ["две\nстроки  текста"]);
        assert_eq!(find("слово-\nдефис", "слово-дефис").len(), 0);
        assert_eq!(find("кое-как", "кое-как"), ["кое-как"]);
        assert_eq!(find("пере\u{ad}нос", "перенос"), ["пере\u{ad}нос"]);
    }
}
