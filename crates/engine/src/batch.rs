//! Reading many pages on several threads.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use koko_mupdf::Document;

use crate::pages::PageTable;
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
        let unchanged: Vec<(usize, u32)> =
            chunk.filter_map(|page| Some((page, self.pages.entries[page].source?))).collect();
        if !unchanged.is_empty() {
            let _ = self.shared.readers.with(|doc| {
                for &(page, source) in &unchanged {
                    (self.work)(doc, source as usize, page);
                }
                Ok(())
            });
            self.finish(unchanged.len());
        }
        let renderer = self.shared.renderer().clone();
        renderer.spawn_background(move || self.run());
    }

    fn finish(&self, count: usize) {
        if self.remaining.fetch_sub(count, Ordering::AcqRel) == count
            && let Some(done) = self.done.lock().unwrap().take()
        {
            done();
        }
    }
}

impl Session {
    /// Calls `work` for every page of a range, in any order and from several threads, then `done` once.
    pub fn for_pages(
        &self,
        range: Range<usize>,
        work: impl Fn(&Document, usize, usize) + Send + Sync + 'static,
        done: impl FnOnce() + Send + 'static,
    ) {
        let shared = self.shared();
        let pages = shared.status().pages;
        let range = range.start.min(pages.len())..range.end.min(pages.len());
        if range.is_empty() {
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
        // Pages with unsaved changes are known only to the document thread.
        let changed: Vec<usize> = batch.range.clone().filter(|&i| batch.pages.entries[i].source.is_none()).collect();
        if !changed.is_empty() {
            let batch = batch.clone();
            shared.read_document(move |doc, table| {
                for &page in &changed {
                    if let Some(index) = table.index_of(batch.pages.entries[page].key) {
                        (batch.work)(doc, index, page);
                    }
                }
                batch.finish(changed.len());
            });
        }
        for _ in 0..shared.renderer().background_threads().min(shared.readers.limit()) {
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
        let count = self.status().pages.len();
        let range = first.0..(last.0 + 1).min(count);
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
                parts.lock().unwrap()[page - first.0] = out;
            },
            move || {
                let mut text = std::mem::take(&mut *collected.lock().unwrap()).concat();
                text.truncate(text.trim_end_matches("\r\n").len());
                done(text);
            },
        );
    }
}
