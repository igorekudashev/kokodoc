//! Extra read-only copies of open files.
//!
//! MuPDF allows one thread at a time inside a document. To interpret many pages at once, every worker
//! borrows its own copy opened from the same file. Fonts and decoded images are still shared between the
//! copies through MuPDF's store. Besides the document itself, files whose pages were inserted can be read in
//! this way until the document is saved.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar};

use kokodoc_mupdf::{Document, Error, Result};

use crate::edits::WRONG_PASSWORD;
use crate::pages::FileId;
use crate::safety::{self, INTERNAL, Mutex, guarded};

/// Memory that the object tables of all copies may take.
const TABLE_BUDGET: usize = 256 << 20;
/// Approximate size of one entry of MuPDF's object table.
const TABLE_ENTRY: usize = 44;
/// A copy is refreshed after this many uses: MuPDF keeps every parsed object in memory.
const USES_BEFORE_REFRESH: u32 = 400;

#[derive(Clone, Debug)]
pub enum Contents {
    File(PathBuf),
    Memory(Arc<Vec<u8>>),
}

#[derive(Clone, Debug)]
pub struct Source {
    pub contents: Contents,
    pub password: Option<String>,
}

impl Source {
    /// Opens the file, with the password if it needs one.
    pub fn open(&self) -> Result<Document> {
        let doc = match &self.contents {
            Contents::File(path) => Document::open(path)?,
            Contents::Memory(data) => Document::open_memory(data.clone())?,
        };
        if doc.needs_password() && !doc.authenticate(self.password.as_deref().unwrap_or_default())? {
            return Err(Error::new(WRONG_PASSWORD));
        }
        Ok(doc)
    }
}

struct Pool {
    source: Source,
    idle: Vec<(Document, u32)>,
    open: usize,
    limit: usize,
}

#[derive(Default)]
pub struct Readers {
    pools: Mutex<HashMap<FileId, Pool>>,
    returned: Condvar,
}

impl Readers {
    /// Adds a file. `objects` is the size of its object table.
    pub fn add(&self, file: FileId, source: Source, objects: usize, threads: usize) {
        let limit = (TABLE_BUDGET / (objects.max(1) * TABLE_ENTRY)).clamp(1, threads.max(1));
        self.pools.lock().insert(file, Pool { source, idle: Vec::new(), open: 0, limit });
    }

    /// Closes all files except one. Copies that are in use at the moment are closed when they come back.
    pub fn keep_only(&self, file: Option<FileId>) {
        let mut pools = self.pools.lock();
        let closed: Vec<Pool> = pools.extract_if(|id, _| Some(*id) != file).map(|(_, pool)| pool).collect();
        drop(pools);
        // Closing documents takes a moment: not while others wait for the lock.
        drop(closed);
        self.returned.notify_all();
    }

    /// How many threads can read a file at the same time.
    pub fn limit(&self, file: FileId) -> usize {
        self.pools.lock().get(&file).map_or(1, |p| p.limit)
    }

    /// Runs `f` with a copy of a file, waiting for a free one if necessary. `None`: the file is closed.
    pub fn with<T>(&self, file: FileId, f: impl FnOnce(&Document) -> Result<T>) -> Option<Result<T>> {
        let mut pools = self.pools.lock();
        let source = loop {
            let pool = pools.get_mut(&file)?;
            if let Some((doc, uses)) = pool.idle.pop() {
                drop(pools);
                return Some(self.use_copy(file, doc, uses + 1, f));
            }
            if pool.open < pool.limit {
                pool.open += 1;
                break pool.source.clone();
            }
            pools = safety::wait(&self.returned, pools);
        };
        drop(pools);

        match guarded(|| source.open()) {
            Ok(doc) => Some(self.use_copy(file, doc, 1, f)),
            Err(e) => {
                self.one_less(file);
                Some(Err(e))
            }
        }
    }

    fn use_copy<T>(&self, file: FileId, doc: Document, uses: u32, f: impl FnOnce(&Document) -> Result<T>) -> Result<T> {
        let result = guarded(|| f(&doc));
        if result.as_ref().is_err_and(|e| e.message == INTERNAL) {
            // Who knows in which state this copy is.
            drop(doc);
            self.one_less(file);
        } else {
            self.give_back(file, doc, uses);
        }
        result
    }

    fn one_less(&self, file: FileId) {
        if let Some(pool) = self.pools.lock().get_mut(&file) {
            pool.open -= 1;
        }
        self.returned.notify_all();
    }

    fn give_back(&self, file: FileId, doc: Document, uses: u32) {
        let uses = if uses >= USES_BEFORE_REFRESH {
            doc.minimize();
            0
        } else {
            uses
        };
        if let Some(pool) = self.pools.lock().get_mut(&file) {
            pool.idle.push((doc, uses));
        }
        self.returned.notify_all();
    }
}
