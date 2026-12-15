//! Sample documents for the integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kokodoc_engine::pages::{PageId, PageKey};
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::session::{Notice, Phase, Session, Status};
use kokodoc_mupdf::{Document, Encryption, Obj, Result, SaveOptions};

pub fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("kokodoc-engine-tests");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

pub fn dict<'d>(doc: &'d Document, entries: &[(&str, Obj<'d>)]) -> Obj<'d> {
    let dict = doc.new_dict().unwrap();
    for (key, value) in entries {
        dict.set(key, value).unwrap();
    }
    dict
}

pub fn numbers<'d>(doc: &'d Document, values: &[f32]) -> Obj<'d> {
    let array = doc.new_array().unwrap();
    for v in values {
        array.push(&doc.new_real(*v).unwrap()).unwrap();
    }
    array
}

/// A new document; `contents` gives the content stream of every page. Helvetica is available as /F1.
pub fn build(sizes_and_contents: &[([f32; 2], String)]) -> Document {
    let doc = Document::create().unwrap();
    fill(&doc, sizes_and_contents).unwrap();
    doc
}

fn fill(doc: &Document, pages: &[([f32; 2], String)]) -> Result<()> {
    let name = |n: &str| doc.new_name(n).unwrap();
    let font = dict(
        doc,
        &[
            ("Type", name("Font")),
            ("Subtype", name("Type1")),
            ("BaseFont", name("Helvetica")),
            ("Encoding", name("WinAnsiEncoding")),
        ],
    );
    let fonts = dict(doc, &[("F1", doc.add_object(&font)?)]);
    let tree = doc.trailer()?.get("Root").unwrap().get("Pages").unwrap();
    let kids = tree.get("Kids").unwrap();
    for ([width, height], content) in pages {
        let page = dict(
            doc,
            &[
                ("Type", name("Page")),
                ("Parent", tree.clone()),
                ("MediaBox", numbers(doc, &[0.0, 0.0, *width, *height])),
                ("Resources", dict(doc, &[("Font", fonts.clone())])),
                ("Contents", doc.add_stream(content.as_bytes(), None, false)?),
            ],
        );
        kids.push(&doc.add_object(&page)?)?;
    }
    tree.set("Count", &doc.new_int(pages.len() as i64)?)
}

pub fn save(doc: &Document, path: &Path, password: Option<&str>) {
    let encryption = match password {
        Some(p) => Encryption::Aes256 { user_password: p.into(), owner_password: "owner".into() },
        None => Encryption::Keep,
    };
    let options = SaveOptions { garbage: 1, compress: true, use_object_streams: true, encryption };
    doc.save_full(path, &options, None).unwrap();
}

/// Pages with the text "Page N" and "Second line"; every tenth page is in landscape format.
pub fn book(path: &Path, count: usize, password: Option<&str>) {
    let pages: Vec<([f32; 2], String)> = (1..=count)
        .map(|n| {
            let size = if n % 10 == 0 { [842.0, 595.0] } else { [595.0, 842.0] };
            let top = size[1] - 60.0;
            let text = format!(
                "0 g 40 {} 60 60 re f BT /F1 18 Tf 120 {top} Td (Page {n}) Tj 0 -24 Td (Second line) Tj ET",
                top - 40.0
            );
            (size, text)
        })
        .collect();
    save(&build(&pages), path, password);
}

/// A document opened the way the program does it.
pub struct Opened {
    pub session: Session,
    pub renderer: Renderer,
}

impl Opened {
    pub fn file(path: &Path) -> Self {
        let renderer = Renderer::new(|| {});
        let opened = Self { session: Session::open(path, &renderer, Arc::new(|| {})), renderer };
        opened.wait("opening", |s| s.phase == Phase::Ready && s.pages.entries.iter().all(|e| e.measured));
        opened
    }

    pub fn new(files: Vec<PathBuf>) -> Self {
        let renderer = Renderer::new(|| {});
        Self { session: Session::create(files, &renderer, Arc::new(|| {})), renderer }
    }

    pub fn wait(&self, what: &str, ready: impl Fn(&Status) -> bool) -> Status {
        let start = Instant::now();
        loop {
            let status = self.session.status();
            if ready(&status) {
                return status;
            }
            let notices = self.session.take_notices();
            assert!(start.elapsed() < Duration::from_secs(20), "waiting too long for {what}: {notices:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits until all commands sent so far have been carried out; returns the notices.
    pub fn settle(&self) -> Vec<Notice> {
        let (send, receive) = std::sync::mpsc::channel();
        self.session.when_done(move || {
            let _ = send.send(());
        });
        receive.recv_timeout(Duration::from_secs(20)).expect("the document does not answer");
        self.wait("writing", |s| s.busy.is_none());
        self.session.take_notices()
    }

    pub fn ids(&self) -> Vec<PageId> {
        self.session.status().pages.entries.iter().map(|e| e.id).collect()
    }

    pub fn keys(&self) -> Vec<PageKey> {
        self.session.status().pages.entries.iter().map(|e| e.key).collect()
    }

    /// First line of every page, read the way the program reads them, with the rotation.
    pub fn texts(&self) -> Vec<String> {
        let status = self.session.status();
        let found = Arc::new(Mutex::new(vec![String::new(); status.pages.len()]));
        let (send, receive) = std::sync::mpsc::channel();
        let collect = found.clone();
        self.session.for_pages(
            0..status.pages.len(),
            move |doc, index, page| collect.lock().unwrap()[page] = first_line(doc, index),
            move || {
                let _ = send.send(());
            },
        );
        receive.recv_timeout(Duration::from_secs(20)).expect("reading pages");
        found.lock().unwrap().clone()
    }

    pub fn draw(&self, page: usize) -> Vec<u8> {
        self.draw_scaled(page, 0.25)
    }

    /// `scale` is in pixels per point; the pixels are RGBA.
    pub fn draw_scaled(&self, page: usize, scale: f32) -> Vec<u8> {
        let entry = self.session.status().pages.entries[page];
        self.draw_key(entry.key, [entry.width, entry.height].map(|s| (s * scale) as u32), scale)
    }

    /// Draws the upper left corner of anything that the program can draw.
    pub fn draw_key(&self, key: PageKey, size: [u32; 2], scale: f32) -> Vec<u8> {
        let id = TileId::new(key, scale, 0, 0, size[0], size[1]);
        self.renderer.set_wanted(self.session.shared(), vec![id]);
        let start = Instant::now();
        loop {
            if let Some(tile) = self.renderer.take_results().into_iter().find(|t| t.id == id) {
                return tile.rgba;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", self.renderer.failure(key));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

pub fn first_line(doc: &Document, index: usize) -> String {
    let text = doc.page_text(index, None).unwrap();
    let count = text.lines.first().map_or(0, |l| l.count);
    let line: String = text.chars[..count].iter().map(|c| c.c).collect();
    match doc.page_info(index).unwrap().rotate {
        0 => line,
        angle => format!("{line}@{angle}"),
    }
}

/// The same for a file on disk.
pub fn on_disk(path: &Path, password: Option<&str>) -> Vec<String> {
    let doc = Document::open(path).unwrap();
    assert!(password.is_none_or(|p| doc.authenticate(p).unwrap()));
    assert!(!doc.info().unwrap().was_repaired, "the file is damaged");
    (0..doc.page_count().unwrap()).map(|i| first_line(&doc, i)).collect()
}
