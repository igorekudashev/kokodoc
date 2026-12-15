//! Files attached to a document.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Opened, book, build, dict, numbers, save, temp};
use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::pdf::Document;
use kokodoc_engine::session::{Action, Notice, Status};

fn file(name: &str, contents: &[u8]) -> PathBuf {
    let path = temp(name);
    std::fs::write(&path, contents).unwrap();
    path
}

fn names(status: &Status) -> Vec<&str> {
    status.files.iter().map(|f| f.name.as_str()).collect()
}

/// Writes an attached file to disk and returns its contents.
fn extract(doc: &Opened, choice: FileChoice) -> Vec<u8> {
    // Tests run at the same time: each result gets a file of its own.
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    let target = temp(&format!("attached-result-{}.bin", NUMBER.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_file(&target);
    doc.session.save_file(choice, &target);
    let notices = doc.settle();
    assert!(matches!(&notices[..], [Notice::FileSaved(path)] if *path == target), "{notices:?}");
    std::fs::read(target).unwrap()
}

#[test]
fn files_are_attached_saved_and_removed() {
    let (path, copy) = (temp("attached.pdf"), temp("attached-copy.pdf"));
    book(&path, 2, None);
    let data: Vec<u8> = (0..300_000u64).map(|i| (i * i % 251) as u8).collect();
    let (text, table) = (file("заметка.txt", "привет".as_bytes()), file("data.bin", &data));
    let doc = Opened::file(&path);
    assert!(doc.session.status().files.is_empty());

    doc.session.attach_files(vec![text.clone(), table]);
    doc.session.attach_files(vec![text]);
    let status = doc.wait("attaching", |s| s.files.len() == 3);
    assert_eq!((status.modified, status.undo), (true, Some(Action::AttachFiles)));
    assert_eq!(names(&status), ["data.bin", "заметка.txt", "заметка.txt"]);
    assert_eq!(status.files[0].size, Some(300_000));

    doc.session.detach_file(status.files[1].key.clone());
    doc.wait("removing", |s| names(s) == ["data.bin", "заметка.txt"]);
    doc.session.undo();
    doc.wait("undo", |s| s.files.len() == 3);
    doc.session.redo();
    doc.wait("redo", |s| s.files.len() == 2);

    // The same from the saved file, whichever way it was saved.
    doc.session.save();
    doc.wait("saving", |s| !s.modified);
    doc.session.save_as(&copy);
    doc.wait("saving a copy", |s| s.path.as_deref() == Some(&copy) && s.busy.is_none());
    drop(doc);
    for path in [&path, &copy] {
        let doc = Opened::file(path);
        let status = doc.wait("the list", |s| s.files.len() == 2);
        assert!(extract(&doc, FileChoice::Listed(status.files[0].key.clone())) == data);
        assert_eq!(extract(&doc, FileChoice::Listed(status.files[1].key.clone())), "привет".as_bytes());
    }

    // Nothing is left of the list when it is empty.
    let doc = Opened::file(&copy);
    let status = doc.wait("the list", |s| s.files.len() == 2);
    status.files.iter().for_each(|f| doc.session.detach_file(f.key.clone()));
    doc.wait("an empty list", |s| s.files.is_empty());
    doc.session.save_as(&copy);
    doc.wait("saving", |s| !s.modified);
    let saved = Document::open(&copy).unwrap();
    let catalogue = saved.trailer().unwrap().get("Root").unwrap();
    assert!(catalogue.get("Names").is_none_or(|n| n.get("EmbeddedFiles").is_none()));
    assert!(std::fs::metadata(&copy).unwrap().len() < 50_000);
}

#[test]
fn files_come_along_when_documents_are_joined() {
    let (first, second) = (temp("attached-first.pdf"), temp("attached-second.pdf"));
    for (path, contents) in [(&first, "один"), (&second, "два")] {
        book(path, 1, None);
        let doc = Opened::file(path);
        doc.session.attach_files(vec![file("same-name.txt", contents.as_bytes())]);
        doc.session.save();
        doc.wait("saving", |s| s.files.len() == 1 && !s.modified);
    }
    let doc = Opened::file(&first);
    doc.session.insert_files(vec![second], None);
    let status = doc.wait("inserting", |s| s.files.len() == 2);
    assert_eq!(names(&status), ["same-name.txt", "same-name.txt"]);
    assert_eq!(status.pages.len(), 2);
    doc.settle();
    let mut contents: Vec<String> = (0..2)
        .map(|i| String::from_utf8(extract(&doc, FileChoice::Listed(status.files[i].key.clone()))).unwrap())
        .collect();
    contents.sort();
    assert_eq!(contents, ["два", "один"]);
    doc.session.undo();
    doc.wait("undo", |s| s.files.len() == 1);
}

#[test]
fn paper_clips_on_pages_give_their_files() {
    let path = temp("attached-note.pdf");
    let doc = build(&[([400.0, 600.0], String::new())]);
    let name = |n: &str| doc.new_name(n).unwrap();
    let contents = doc.add_stream(b"pinned", None, false).unwrap();
    let file = [("Type", name("Filespec")), ("F", doc.new_text("C:\\x\\план: 1.txt").unwrap())];
    let file = dict(&doc, &file);
    file.set("EF", &dict(&doc, &[("F", contents)])).unwrap();
    let link = dict(&doc, &[("Subtype", name("Link")), ("Rect", numbers(&doc, &[0.0, 0.0, 10.0, 10.0]))]);
    let note = [("Subtype", name("FileAttachment")), ("Rect", numbers(&doc, &[100.0, 500.0, 120.0, 520.0]))];
    let note = dict(&doc, &note);
    note.set("FS", &doc.add_object(&file).unwrap()).unwrap();
    let notes = doc.new_array().unwrap();
    for annotation in [link, note] {
        notes.push(&doc.add_object(&annotation).unwrap()).unwrap();
    }
    doc.page_object(0).unwrap().set("Annots", &notes).unwrap();
    save(&doc, &path, None);

    let doc = Opened::file(&path);
    let key = doc.session.status().pages.entries[0].key;
    doc.wait("the page", |_| doc.session.page_details(key).is_some());
    let details = doc.session.page_details(key).unwrap();
    let [clip] = &details.files[..] else { panic!("{:?}", details.files) };
    assert_eq!((clip.index, clip.name.as_str()), (1, "план_ 1.txt"));
    assert!((clip.rect.y0 - 80.0).abs() < 0.01 && (clip.rect.x1 - 120.0).abs() < 0.01, "{clip:?}");
    assert_eq!(extract(&doc, FileChoice::OnPage(doc.ids()[0], 1)), b"pinned");
}
