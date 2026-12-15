//! Extra read-only copies of an open file.
//!
//! MuPDF allows one thread at a time inside a document. To interpret many pages at once, every worker
//! borrows its own copy opened from the same file. Fonts and decoded images are still shared between the
//! copies through MuPDF's store.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex};

use koko_mupdf::{Document, Error, Result};

/// Memory that the object tables of all copies may take.
const TABLE_BUDGET: usize = 256 << 20;
/// Approximate size of one entry of MuPDF's object table.
const TABLE_ENTRY: usize = 44;
/// A copy is refreshed after this many uses: MuPDF keeps every parsed object in memory.
const USES_BEFORE_REFRESH: u32 = 400;

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub password: Option<String>,
}

struct Pool {
    source: Option<Source>,
    /// Changes when the file on disk is replaced; older copies are dropped instead of returned.
    generation: u64,
    idle: Vec<(Document, u32)>,
    open: usize,
    limit: usize,
}

pub struct Readers {
    pool: Mutex<Pool>,
    returned: Condvar,
}

impl Readers {
    pub fn new() -> Self {
        Self {
            pool: Mutex::new(Pool { source: None, generation: 0, idle: Vec::new(), open: 0, limit: 1 }),
            returned: Condvar::new(),
        }
    }

    /// Sets the file to read. `objects` is the size of its object table.
    pub fn set_source(&self, source: Option<Source>, objects: usize, threads: usize) {
        let mut pool = self.pool.lock().unwrap();
        pool.source = source;
        pool.generation += 1;
        pool.open -= pool.idle.len();
        pool.idle.clear();
        pool.limit = (TABLE_BUDGET / (objects.max(1) * TABLE_ENTRY)).clamp(1, threads.max(1));
        self.returned.notify_all();
    }

    pub fn limit(&self) -> usize {
        self.pool.lock().unwrap().limit
    }

    /// Runs `f` with a copy of the document, waiting for a free one if necessary.
    pub fn with<T>(&self, f: impl FnOnce(&Document) -> Result<T>) -> Result<T> {
        let mut pool = self.pool.lock().unwrap();
        let (source, generation) = loop {
            let Some(source) = pool.source.clone() else { return Err(Error::new("the file is closed")) };
            if let Some((doc, uses)) = pool.idle.pop() {
                let generation = pool.generation;
                drop(pool);
                let result = f(&doc);
                self.give_back(doc, uses + 1, generation);
                return result;
            }
            if pool.open < pool.limit {
                pool.open += 1;
                break (source, pool.generation);
            }
            pool = self.returned.wait(pool).unwrap();
        };
        drop(pool);

        let opened = Document::open(&source.path).and_then(|doc| {
            if doc.needs_password() && !doc.authenticate(source.password.as_deref().unwrap_or_default())? {
                return Err(Error::new("wrong password"));
            }
            Ok(doc)
        });
        match opened {
            Ok(doc) => {
                let result = f(&doc);
                self.give_back(doc, 1, generation);
                result
            }
            Err(e) => {
                let mut pool = self.pool.lock().unwrap();
                pool.open = pool.open.saturating_sub(1);
                drop(pool);
                self.returned.notify_one();
                Err(e)
            }
        }
    }

    fn give_back(&self, doc: Document, uses: u32, generation: u64) {
        let uses = if uses >= USES_BEFORE_REFRESH {
            doc.minimize();
            0
        } else {
            uses
        };
        let mut pool = self.pool.lock().unwrap();
        if pool.generation == generation {
            pool.idle.push((doc, uses));
        } else {
            // The count was reset for idle copies only: this one was borrowed at that moment.
            pool.open = pool.open.saturating_sub(1);
        }
        drop(pool);
        self.returned.notify_one();
    }
}

impl Default for Readers {
    fn default() -> Self {
        Self::new()
    }
}
