//! Reading many pages on several threads.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kokodoc_mupdf::Document;

use crate::pages::{PageSource, PageTable};
use crate::safety::Mutex;
use crate::session::{Session, Shared};

/// Pages per task. Tasks are short so that drawing can come in between.
const CHUNK: usize = 8;

/// Called with a document, the index of the page in this document and the page number.
type Work = dyn Fn(&Document, usize, usize) + Send + Sync;

struct Batch {
    shared: Arc<Shared>,
    pages: Arc<PageTable>,
    range: Range<usize>,
    next: AtomicUsize,
    remaining: AtomicUsize,
    work: Box<Work>,
    done: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Batch {
    fn run(self: Arc<Self>) {
        let from = self.range.start + self.next.fetch_add(CHUNK, Ordering::Relaxed);
        if from >= self.range.end {
            return;
        }
        let chunk = from..(from + CHUNK).min(self.range.end);
        let unchanged: Vec<(usize, PageSource)> =
            chunk.filter_map(|page| Some((page, self.pages.entries[page].source?))).collect();
        let left = self.shared.read_sources(&unchanged, &self.work);
        self.finish(unchanged.len() - left.len());
        self.clone().read_changed(left);
        let renderer = self.shared.renderer().clone();
        renderer.spawn_background(move || self.run());
    }

    /// Pages with unsaved changes are known only to the document thread.
    fn read_changed(self: Arc<Self>, pages: Vec<usize>) {
        let pages = pages.into_iter().map(|page| (page, self.pages.entries[page].key)).collect();
        let shared = self.shared.clone();
        shared.read_changed(pages, move |found, page| {
            if let Some((doc, index)) = found {
                (self.work)(doc, index, page);
            }
            self.finish(1);
        });
    }

    fn finish(&self, count: usize) {
        if count > 0
            && self.remaining.fetch_sub(count, Ordering::AcqRel) == count
            && let Some(done) = self.done.lock().take()
        {
            done();
        }
    }
}

impl Session {
    /// Calls `work` for PDF pages, in any order and from several threads, then `done` once.
    pub fn for_pages(
        &self,
        range: Range<usize>,
        work: impl Fn(&Document, usize, usize) + Send + Sync + 'static,
        done: impl FnOnce() + Send + 'static,
    ) {
        let shared = self.shared();
        let pages = shared.status().pages;
        let range = range.start.min(pages.len())..range.end.min(pages.len());
        if range.is_empty() || !self.is_pdf() {
            return done();
        }
        let batch = Arc::new(Batch {
            shared: shared.clone(),
            remaining: AtomicUsize::new(range.len()),
            next: AtomicUsize::new(0),
            work: Box::new(work),
            done: Mutex::new(Some(Box::new(done))),
            pages,
            range,
        });
        let changed = batch.range.clone().filter(|&i| batch.pages.entries[i].source.is_none()).collect();
        batch.clone().read_changed(changed);
        for _ in 0..shared.reading_threads() {
            let batch = batch.clone();
            shared.renderer().spawn_background(move || batch.run());
        }
    }

    /// Text between two positions (page and character), collected in the background.
    pub fn collect_text(
        &self,
        first: (usize, usize),
        last: (usize, usize),
        done: impl FnOnce(String) + Send + 'static,
    ) {
        let table = self.status().pages;
        let range = first.0..last.0.saturating_add(1).min(table.len());
        if let Some(word) = &self.shared().word {
            let snapshots = word.snapshot();
            std::thread::spawn(move || {
                let mut out = String::new();
                for page in range {
                    let Some(p) = snapshots.get(&table.entries[page].key) else { continue };
                    let start = if page == first.0 { first.1 } else { 0 };
                    let end = if page == last.0 { last.1 } else { usize::MAX };
                    let mut pos = 0;
                    for line in p.plain().lines() {
                        let count = line.chars().count();
                        let a = start.saturating_sub(pos);
                        let b = end.saturating_sub(pos).min(count);
                        if a < b {
                            out.extend(line.chars().skip(a).take(b - a));
                            out.push_str("\r\n");
                        }
                        pos += count;
                    }
                }
                out.truncate(out.trim_end_matches("\r\n").len());
                done(out);
            });
            return;
        }
        if self.is_diagram() {
            let status = self.status();
            let pages = range
                .filter_map(|page| Some((page, self.page_details(status.pages.entries[page].key)?)))
                .collect::<Vec<_>>();
            self.shared().renderer().spawn_background(move || {
                let mut out = String::new();
                for (page, d) in pages {
                    let start = if page == first.0 { first.1 } else { 0 };
                    let end = if page == last.0 { last.1 } else { usize::MAX };
                    for line in &d.text.lines {
                        let (a, b) = (line.first.max(start), (line.first + line.count).min(end));
                        if a < b {
                            out.extend(d.text.chars[a..b].iter().map(|c| c.c));
                            out.push_str("\r\n");
                        }
                    }
                }
                out.truncate(out.trim_end_matches("\r\n").len());
                done(out);
            });
            return;
        }
        let parts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(vec![String::new(); range.len()]));
        let collected = parts.clone();
        self.for_pages(
            range,
            move |doc, index, page| {
                let text = doc.page_text(index, None).unwrap_or_default();
                let start = if page == first.0 { first.1 } else { 0 };
                let end = if page == last.0 { last.1 } else { usize::MAX };
                let mut out = String::new();
                for line in &text.lines {
                    let (a, b) = (line.first.max(start), (line.first + line.count).min(end));
                    if a < b {
                        out.extend(text.chars[a..b].iter().map(|c| c.c));
                        out.push_str("\r\n");
                    }
                }
                parts.lock()[page - first.0] = out;
            },
            move || {
                let mut text = std::mem::take(&mut *collected.lock()).concat();
                text.truncate(text.trim_end_matches("\r\n").len());
                done(text);
            },
        );
    }
}
