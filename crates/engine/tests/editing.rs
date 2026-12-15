//! Changing the list of pages, undo, saving in all variants.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{book, temp};
use koko_engine::pages::{PageId, PageKey};
use koko_engine::pdf::{Document, Encryption, SaveOptions};
use koko_engine::render::{Renderer, TileId};
use koko_engine::search::Query;
use koko_engine::session::{Action, Notice, Phase, Session, Status};

struct Opened {
    session: Session,
    renderer: Renderer,
}

impl Opened {
    fn file(path: &Path) -> Self {
        let renderer = Renderer::new(|| {});
        let opened = Self { session: Session::open(path, &renderer, Arc::new(|| {})), renderer };
        opened.wait("opening", |s| s.phase == Phase::Ready && s.pages.entries.iter().all(|e| e.measured));
        opened
    }

    fn new(files: Vec<PathBuf>) -> Self {
        let renderer = Renderer::new(|| {});
        Self { session: Session::create(files, &renderer, Arc::new(|| {})), renderer }
    }

    fn wait(&self, what: &str, ready: impl Fn(&Status) -> bool) -> Status {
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
    fn settle(&self) -> Vec<Notice> {
        let (send, receive) = std::sync::mpsc::channel();
        let last = self.session.status().pages.len().saturating_sub(1);
        // Reading goes through the same queue as the commands.
        self.session.collect_text((last, 0), (last, 0), move |_| {
            let _ = send.send(());
        });
        let _ = receive.recv_timeout(Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(30));
        self.wait("writing", |s| s.busy.is_none());
        self.session.take_notices()
    }

    fn ids(&self) -> Vec<PageId> {
        self.session.status().pages.entries.iter().map(|e| e.id).collect()
    }

    fn keys(&self) -> Vec<PageKey> {
        self.session.status().pages.entries.iter().map(|e| e.key).collect()
    }

    /// First line of every page, read the way the program reads them, with the rotation.
    fn texts(&self) -> Vec<String> {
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

    fn draw(&self, page: usize) -> Vec<u8> {
        let entry = self.session.status().pages.entries[page];
        let id = TileId::new(entry.key, 0.25, 0, 0, entry.width as u32 / 4, entry.height as u32 / 4);
        self.renderer.set_wanted(self.session.shared(), vec![id]);
        let start = Instant::now();
        loop {
            if let Some(tile) = self.renderer.take_results().into_iter().find(|t| t.id == id) {
                return tile.rgba;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", self.renderer.failure(entry.key));
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn first_line(doc: &Document, index: usize) -> String {
    let text = doc.page_text(index, None).unwrap();
    let count = text.lines.first().map_or(0, |l| l.count);
    let line: String = text.chars[..count].iter().map(|c| c.c).collect();
    match doc.page_info(index).unwrap().rotate {
        0 => line,
        angle => format!("{line}@{angle}"),
    }
}

/// The same for a file on disk.
fn on_disk(path: &Path, password: Option<&str>) -> Vec<String> {
    let doc = Document::open(path).unwrap();
    assert!(password.is_none_or(|p| doc.authenticate(p).unwrap()));
    assert!(!doc.info().unwrap().was_repaired, "the file is damaged");
    (0..doc.page_count().unwrap()).map(|i| first_line(&doc, i)).collect()
}

fn pages(numbers: &[usize]) -> Vec<String> {
    numbers.iter().map(|n| format!("Page {n}")).collect()
}

/// No temporary files are left next to a file.
fn assert_tidy(path: &Path) {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&format!("~{name}")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn pages_are_deleted_moved_and_turned() {
    let path = temp("edit-pages.pdf");
    book(&path, 6, None);
    let doc = Opened::file(&path);
    let (ids, keys) = (doc.ids(), doc.keys());
    let session = &doc.session;

    session.delete_pages(vec![ids[1], ids[4]]);
    session.move_pages(vec![ids[5], ids[3]], Some(ids[0]));
    session.rotate_pages(vec![ids[3]], 1);
    let status = doc.wait("three steps", |s| s.undo == Some(Action::RotatePages));
    assert_eq!(doc.texts(), ["Page 4@90", "Page 6", "Page 1", "Page 3"]);
    assert_eq!(doc.ids(), [ids[3], ids[5], ids[0], ids[2]]);
    assert_eq!((status.modified, status.redo), (true, None));
    let turned = status.pages.entries[0];
    assert!(turned.width > turned.height && turned.key != keys[3] && turned.source.is_none());
    assert!(doc.draw(0).chunks(4).any(|p| p[0] < 100), "changed pages are drawn as well");

    // Going back brings back the same keys, so pictures that are still in memory fit again.
    (0..3).for_each(|_| session.undo());
    let status = doc.wait("undo", |s| s.undo.is_none());
    assert_eq!((doc.keys(), doc.texts()), (keys.clone(), pages(&[1, 2, 3, 4, 5, 6])));
    assert_eq!((status.modified, status.redo), (false, Some(Action::DeletePages)));
    (0..3).for_each(|_| session.redo());
    doc.wait("redo", |s| s.redo.is_none());
    assert_eq!(doc.texts(), ["Page 4@90", "Page 6", "Page 1", "Page 3"]);

    // A new step after undo replaces the undone ones.
    (0..2).for_each(|_| session.undo());
    session.insert_blank(Some(ids[2]));
    let status = doc.wait("a new step", |s| s.undo == Some(Action::InsertPages));
    assert_eq!(status.redo, None);
    assert_eq!(doc.texts(), ["Page 1", "", "Page 3", "Page 4", "Page 6"]);
}

#[test]
fn the_last_page_cannot_be_deleted() {
    let path = temp("edit-last.pdf");
    book(&path, 2, None);
    let doc = Opened::file(&path);
    doc.session.delete_pages(doc.ids());
    let notices = doc.settle();
    assert!(matches!(&notices[..], [Notice::Failed(Action::DeletePages, _)]), "{notices:?}");
    assert_eq!(doc.texts(), pages(&[1, 2]));
    // Nothing happens when pages are moved to where they are.
    doc.session.move_pages(vec![doc.ids()[0]], Some(doc.ids()[1]));
    doc.settle();
    assert_eq!(doc.session.status().undo, None);
}

#[test]
fn saving_adds_changes_to_the_file() {
    let path = temp("edit-save.pdf");
    book(&path, 5, None);
    let before = std::fs::read(&path).unwrap();
    let doc = Opened::file(&path);
    let ids = doc.ids();

    doc.session.delete_pages(vec![ids[0]]);
    doc.session.rotate_pages(vec![ids[2]], -1);
    doc.session.save();
    let status = doc.wait("saving", |s| s.undo == Some(Action::RotatePages) && !s.modified);
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
    assert_eq!(on_disk(&path, None), ["Page 2", "Page 3@270", "Page 4", "Page 5"]);
    assert_eq!(doc.texts(), on_disk(&path, None), "other threads read the new file");
    assert!(status.pages.entries.iter().all(|e| e.source.is_some()));

    // The history goes on.
    doc.session.undo();
    doc.session.undo();
    let status = doc.wait("undo", |s| s.undo.is_none());
    assert!(status.modified, "the file has the changed version now");
    assert_eq!(doc.texts(), pages(&[1, 2, 3, 4, 5]));
    doc.session.save();
    doc.wait("saving again", |s| !s.modified);
    assert_eq!(on_disk(&path, None), pages(&[1, 2, 3, 4, 5]));
    doc.session.redo();
    doc.wait("redo", |s| s.undo.is_some());
    assert_eq!(doc.texts(), pages(&[2, 3, 4, 5]));
}

#[test]
fn searching_goes_on_after_saving() {
    let path = temp("edit-search.pdf");
    book(&path, 40, None);
    let doc = Opened::file(&path);
    doc.session.delete_pages(doc.ids()[..10].to_vec());
    doc.session.rotate_pages(doc.ids()[20..30].to_vec(), 2);
    doc.session.save();
    doc.session.rotate_pages(doc.ids()[30..].to_vec(), 2);
    doc.wait("changes", |s| s.modified && s.undo == Some(Action::RotatePages) && s.pages.len() == 30);
    doc.settle();
    let search = doc.session.search(Query::new("page").unwrap(), 5);
    doc.wait("searching", |_| search.is_finished());
    assert_eq!((search.hit_count(), search.progress()), (30, (30, 30)));
}

#[test]
fn files_are_inserted_and_joined() {
    let (path, other) = (temp("edit-join.pdf"), temp("edit-other.pdf"));
    book(&path, 3, None);
    book(&other, 12, None);
    let picture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/turned.jpg");
    let doc = Opened::file(&path);
    let third = doc.ids()[2];
    doc.session.insert_files(vec![other.clone(), picture], Some(third));
    let status = doc.wait("inserting", |s| s.pages.len() == 16);
    let expected = [pages(&[1, 2]), pages(&(1..=12).collect::<Vec<_>>()), vec![String::new()], pages(&[3])].concat();
    assert_eq!(doc.texts(), expected);
    let notices = doc.settle();
    let first_new = status.pages.entries[2].id;
    assert!(matches!(notices[..], [Notice::Inserted(id, 13)] if id == first_new), "{notices:?}");
    let sources: Vec<bool> = status.pages.entries.iter().map(|e| e.source.is_some()).collect();
    assert_eq!(sources.iter().filter(|s| !**s).count(), 1, "only the picture is unknown to other threads");

    // The picture was taken with the camera held sideways: red belongs to the top, blue to the bottom.
    let entry = status.pages.entries[14];
    assert!(entry.height > entry.width * 1.9 && entry.height < 842.5, "{entry:?}");
    let rgba = doc.draw(14);
    let (top, bottom) = (&rgba[..4], &rgba[rgba.len() - 4..]);
    assert!(top[0] > 200 && top[2] < 80, "{top:?}");
    assert!(bottom[2] > 200 && bottom[0] < 80, "{bottom:?}");

    doc.session.save();
    doc.wait("saving", |s| !s.modified);
    assert_eq!(on_disk(&path, None), expected);
    assert_eq!(doc.texts(), expected);
    doc.session.undo();
    doc.wait("undo", |s| s.pages.len() == 3);
    assert_eq!(doc.texts(), pages(&[1, 2, 3]));
}

#[test]
fn encrypted_files_ask_for_their_password() {
    let (path, other) = (temp("edit-plain.pdf"), temp("edit-secret.pdf"));
    book(&path, 2, None);
    book(&other, 3, Some("ключ"));
    let doc = Opened::file(&path);
    doc.session.insert_files(vec![other], None);
    let Some(Notice::PasswordNeeded { mut insertion, file: 0, wrong: false }) = doc.settle().pop() else {
        panic!("the password was not asked for")
    };
    assert_eq!((doc.session.status().pages.len(), doc.session.status().undo), (2, None));
    insertion.files[0].password = Some("не тот".into());
    doc.session.insert(insertion.clone());
    assert!(matches!(doc.settle()[..], [Notice::PasswordNeeded { wrong: true, .. }]));
    insertion.files[0].password = Some("ключ".into());
    doc.session.insert(insertion);
    doc.wait("inserting", |s| s.pages.len() == 5);
    assert_eq!(doc.texts(), pages(&[1, 2, 1, 2, 3]));
}

#[test]
fn encrypted_documents_stay_encrypted() {
    let (path, copy) = (temp("edit-locked.pdf"), temp("edit-locked-copy.pdf"));
    book(&path, 4, Some("ключ"));
    let renderer = Renderer::new(|| {});
    let doc = Opened { session: Session::open(&path, &renderer, Arc::new(|| {})), renderer };
    doc.wait("the question", |s| matches!(s.phase, Phase::NeedsPassword { wrong: false, .. }));
    doc.session.enter_password("ключ");
    doc.wait("opening", |s| s.phase == Phase::Ready);

    doc.session.delete_pages(vec![doc.ids()[1]]);
    doc.session.save();
    doc.wait("saving", |s| s.undo.is_some() && !s.modified);
    assert_eq!(on_disk(&path, Some("ключ")), pages(&[1, 3, 4]));
    assert_eq!(doc.texts(), pages(&[1, 3, 4]));

    doc.session.delete_pages(vec![doc.ids()[0]]);
    doc.session.save_as(&copy);
    doc.wait("saving a copy", |s| s.path.as_deref() == Some(&copy));
    assert!(Document::open(&copy).unwrap().needs_password());
    assert_eq!(on_disk(&copy, Some("ключ")), pages(&[3, 4]));
    assert_eq!(doc.texts(), pages(&[3, 4]));
}

#[test]
fn saving_under_a_new_name_starts_a_clean_file() {
    let (path, copy) = (temp("edit-original.pdf"), temp("edit-copy.pdf"));
    book(&path, 30, None);
    let original = std::fs::read(&path).unwrap();
    let doc = Opened::file(&path);
    let keys = doc.keys();
    doc.session.delete_pages(doc.ids()[..25].to_vec());
    doc.session.save_as(&copy);
    let status = doc.wait("saving", |s| s.path.as_deref() == Some(&copy) && s.busy.is_none());
    assert_eq!((status.modified, status.undo, status.needs_name), (false, None, false));
    assert_eq!(doc.keys(), keys[25..], "pictures stay valid");
    assert_eq!(std::fs::read(&path).unwrap(), original, "the old file stays as it was");
    assert_eq!(on_disk(&copy, None), pages(&[26, 27, 28, 29, 30]));
    assert!(std::fs::metadata(&copy).unwrap().len() < original.len() as u64 / 2);
    assert_tidy(&copy);

    // Work goes on with the new file, also when it replaces itself.
    doc.session.rotate_pages(vec![doc.ids()[0]], 2);
    doc.session.save();
    doc.wait("saving changes", |s| s.undo.is_some() && !s.modified);
    doc.session.move_pages(vec![doc.ids()[0]], None);
    doc.session.save_as(&copy);
    doc.wait("replacing the file", |s| s.undo.is_none() && s.busy.is_none());
    assert_eq!(on_disk(&copy, None), ["Page 27", "Page 28", "Page 29", "Page 30", "Page 26@180"]);
    assert_eq!(doc.texts(), on_disk(&copy, None));
    assert_tidy(&copy);
}

#[test]
fn pages_are_extracted_with_their_changes() {
    let (path, part) = (temp("edit-whole.pdf"), temp("edit-part.pdf"));
    book(&path, 20, None);
    let doc = Opened::file(&path);
    let ids = doc.ids();
    doc.session.rotate_pages(vec![ids[4]], 1);
    doc.session.extract(vec![ids[15], ids[4], ids[2]], &part);
    doc.wait("extracting", |_| part.exists() && on_disk(&part, None).len() == 3);
    assert_eq!(on_disk(&part, None), ["Page 3", "Page 5@90", "Page 16"]);
    let status = doc.wait("the end", |s| s.busy.is_none());
    assert_eq!((status.pages.len(), status.path.as_deref()), (20, Some(path.as_path())));
    assert!(matches!(doc.settle()[..], [Notice::Extracted(_)]));
    assert_tidy(&part);
}

#[test]
fn a_new_document_is_made_from_files() {
    let (first, second, result) = (temp("edit-a.pdf"), temp("edit-b.pdf"), temp("edit-new.pdf"));
    book(&first, 2, None);
    book(&second, 2, Some("ключ"));
    let picture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/half.png");
    let doc = Opened::new(vec![first, picture, second.clone()]);
    doc.wait("the password", |s| s.phase == Phase::NeedsPassword { file: second.clone(), wrong: false });
    doc.session.enter_password("ключ");
    let status = doc.wait("opening", |s| s.phase == Phase::Ready && !s.pages.is_empty());
    let expected = [pages(&[1, 2]), vec![String::new()], pages(&[1, 2])].concat();
    assert_eq!(doc.texts(), expected);
    assert_eq!((status.modified, status.needs_name, status.undo, status.path), (true, true, None, None));
    // The transparent half of the picture shows the paper.
    let rgba = doc.draw(2);
    assert!(rgba[..3] == [0, 160, 0] && rgba[rgba.len() - 4..] == [255; 4], "{:?}", &rgba[..4]);

    doc.session.rotate_pages(vec![doc.ids()[0]], 1);
    doc.session.save_as(&result);
    doc.wait("saving", |s| s.path.as_deref() == Some(&result) && !s.modified);
    assert_eq!(on_disk(&result, None)[0], "Page 1@90");
    assert_eq!(on_disk(&result, None)[1..], expected[1..]);
}

#[test]
fn damaged_files_are_changed_and_saved_under_a_name() {
    let (path, result) = (temp("edit-damaged.pdf"), temp("edit-repaired.pdf"));
    book(&path, 5, None);
    let classic = SaveOptions { garbage: 1, compress: true, use_object_streams: false, encryption: Encryption::Keep };
    Document::open(&path).unwrap().save_full(&result, &classic, None).unwrap();
    // Cut off the end with the table of objects.
    let mut data = std::fs::read(&result).unwrap();
    data.truncate(data.len() - 150);
    std::fs::write(&path, &data).unwrap();
    let doc = Opened::file(&path);
    let status = doc.session.status();
    assert!(status.needs_name && status.info.was_repaired && !status.modified);
    assert_eq!(doc.texts().len(), 5);

    doc.session.delete_pages(vec![doc.ids()[0]]);
    doc.session.rotate_pages(vec![doc.ids()[1]], 1);
    doc.session.undo();
    doc.wait("changes", |s| s.redo == Some(Action::RotatePages));
    assert_eq!(doc.texts(), pages(&[2, 3, 4, 5]));
    doc.session.save();
    assert!(matches!(doc.settle()[..], [Notice::Failed(Action::Save, _)]));
    doc.session.save_as(&result);
    doc.wait("saving", |s| s.path.as_deref() == Some(&result) && !s.modified && !s.needs_name);
    assert_eq!(on_disk(&result, None), pages(&[2, 3, 4, 5]));
    assert_eq!(std::fs::read(&path).unwrap(), data);
}

#[test]
fn a_cancelled_save_changes_nothing() {
    let (path, target) = (temp("edit-cancel.pdf"), temp("edit-cancelled.pdf"));
    book(&path, 2000, None);
    std::fs::write(&target, "old contents").unwrap();
    let doc = Opened::file(&path);
    doc.session.delete_pages(vec![doc.ids()[0]]);
    doc.session.save_as(&target);
    doc.wait("the beginning", |s| s.busy.is_some());
    doc.session.cancel();
    let notices = doc.settle();
    assert!(
        matches!(&notices[..], [Notice::Failed(Action::SaveAs, reason)] if reason.contains("cancelled")),
        "{notices:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"old contents");
    assert_tidy(&target);
    let status = doc.session.status();
    assert_eq!((status.modified, status.undo, status.path.as_deref()), (true, Some(Action::DeletePages), Some(&*path)));
}
