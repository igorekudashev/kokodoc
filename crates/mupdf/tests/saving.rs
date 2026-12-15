//! Saving, undo across saves, independent copies, passwords.

mod common;

use common::{add_page, full_save, sample, temp};
use kokodoc_mupdf::{Document, Encryption, SaveOptions, SaveProgress};

#[test]
fn repeated_saves_only_append() {
    let path = temp("добавка.pdf");
    sample().save_full(&path, &full_save(), None).unwrap();
    let mut previous = std::fs::read(&path).unwrap();

    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    for angle in [90, 180, 270, 0] {
        doc.operation("rotate", |d| d.page_object(0)?.set("Rotate", &d.new_int(angle)?)).unwrap();
        let progress = SaveProgress::default();
        let written = doc.save_changes(&path, Some(&progress)).unwrap();

        let saved = std::fs::read(&path).unwrap();
        assert!(saved.starts_with(&previous), "old contents must stay untouched");
        assert_eq!(written as usize, saved.len() - previous.len());
        assert_eq!(progress.written(), written);
        let reopened = Document::open(&path).unwrap();
        assert_eq!(i64::from(reopened.page_info(0).unwrap().rotate), angle);
        assert!(!reopened.info().unwrap().was_repaired);
        previous = saved;
    }
}

/// The editor and the history know objects by their numbers, so a number that was given to an object once is never
/// given to another one, not even after the object was taken back and the document saved.
#[test]
fn numbers_are_used_once() {
    for use_object_streams in [false, true] {
        let path = temp(if use_object_streams { "numbers-objstm.pdf" } else { "numbers.pdf" });
        sample().save_full(&path, &SaveOptions { use_object_streams, ..full_save() }, None).unwrap();
        let doc = Document::open(&path).unwrap();
        doc.enable_journal().unwrap();
        let add = |count: i64| {
            let mut last = 0;
            doc.operation("add", |d| {
                for n in 0..count {
                    let object = d.add_object(&d.new_int(n)?)?;
                    d.page_object(0)?.set("Extra", &object)?;
                    last = object.number().unwrap();
                }
                Ok(())
            })
            .unwrap();
            last
        };
        let undone = add(5);
        doc.undo().unwrap();
        doc.operation("rotate", |d| d.page_object(0)?.set("Rotate", &d.new_int(90)?)).unwrap();
        doc.save_changes(&path, None).unwrap();
        let new = add(1);
        assert!(new > undone, "{new} was used before, up to {undone}");

        // In the file the table ends with the last object.
        doc.undo().unwrap();
        doc.operation("turn back", |d| d.page_object(0)?.set("Rotate", &d.new_int(0)?)).unwrap();
        doc.save_changes(&path, None).unwrap();
        let data = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&data);
        let size = text.rsplit("/Size ").next().unwrap().split(|c: char| !c.is_ascii_digit()).next().unwrap();
        assert!(size.parse::<i32>().unwrap() <= undone, "the table has {size} entries");
        assert_eq!(Document::open(&path).unwrap().page_count().unwrap(), 1);
    }
}

/// Something that was tried and taken back leaves the history as it was, including steps that can be redone.
#[test]
fn taken_back_operations_keep_the_history() {
    let doc = sample();
    doc.enable_journal().unwrap();
    let rotate = |angle: i64| doc.page_object(0).unwrap().set("Rotate", &doc.new_int(angle).unwrap()).unwrap();
    for angle in [90, 180] {
        let operation = doc.begin_operation("rotate").unwrap();
        rotate(angle);
        add_page(&doc);
        operation.leave_open();
        doc.end_operation().unwrap();
    }
    for undone in 1..=2 {
        doc.undo().unwrap();
        let operation = doc.begin_operation("a try").unwrap();
        rotate(270);
        (0..5).for_each(|_| add_page(&doc));
        drop(operation);
        assert_eq!(doc.undo_state().unwrap(), (2 - undone, 2));
    }
    doc.redo().unwrap();
    doc.redo().unwrap();
    assert_eq!((doc.page_info(0).unwrap().rotate, doc.page_count().unwrap()), (180, 3));

    // A step that is complete takes the place of the undone ones.
    doc.undo().unwrap();
    let operation = doc.begin_operation("another").unwrap();
    rotate(270);
    operation.leave_open();
    doc.end_operation().unwrap();
    assert_eq!(doc.undo_state().unwrap(), (2, 2));
    doc.undo().unwrap();
    doc.undo().unwrap();
    assert_eq!((doc.page_info(0).unwrap().rotate, doc.undo_state().unwrap()), (0, (0, 2)));
}

/// Changing a part of a copy must not reach the original, not even when the change is taken back.
#[test]
fn copies_share_nothing() {
    let doc = sample();
    doc.enable_journal().unwrap();
    let mut number = 0;
    doc.operation("prepare", |d| {
        let (outer, inner) = (d.new_dict()?, d.new_dict()?);
        inner.set("One", &d.new_int(1)?)?;
        outer.set("Inner", &inner)?;
        number = d.add_object(&outer)?.number().unwrap();
        Ok(())
    })
    .unwrap();
    let original = || doc.object(number).unwrap().get("Inner").unwrap().len();

    let operation = doc.begin_operation("change a copy").unwrap();
    let copy = doc.add_object(&doc.object(number).unwrap().copy().unwrap()).unwrap();
    let inner = copy.get("Inner").unwrap();
    inner.set("Two", &doc.add_object(&doc.new_int(2).unwrap()).unwrap()).unwrap();
    assert_eq!((inner.len(), original()), (2, 1));
    drop((inner, copy));
    drop(operation);
    assert_eq!(original(), 1);
}

/// The same scenario for both file layouts: classic tables and compressed object streams.
#[test]
fn undo_works_across_saves() {
    for use_object_streams in [false, true] {
        let path = temp(if use_object_streams { "undo-objstm.pdf" } else { "undo.pdf" });
        sample().save_full(&path, &SaveOptions { use_object_streams, ..full_save() }, None).unwrap();
        let doc = Document::open(&path).unwrap();
        doc.enable_journal().unwrap();
        let rotate =
            |angle: i64| doc.operation("rotate", |d| d.page_object(0)?.set("Rotate", &d.new_int(angle)?)).unwrap();
        let save = || doc.save_changes(&path, None).unwrap();
        let on_disk = || {
            let d = Document::open(&path).unwrap();
            assert!(!d.info().unwrap().was_repaired);
            assert_eq!(d.page_text(0, None).unwrap().chars.len(), 5);
            d.page_info(0).unwrap().rotate
        };
        let in_memory = || doc.page_info(0).unwrap().rotate;

        rotate(90);
        assert!(doc.has_changes().unwrap());
        save();
        assert_eq!((on_disk(), doc.has_changes().unwrap()), (90, false));
        assert_eq!(save(), 0, "nothing changed, nothing is written");

        rotate(180);
        doc.undo().unwrap();
        assert!(!doc.has_changes().unwrap(), "back to the saved state");

        doc.undo().unwrap();
        assert_eq!((in_memory(), doc.has_changes().unwrap()), (0, true), "undo past the save");
        save();
        assert_eq!(on_disk(), 0);

        doc.redo().unwrap();
        doc.redo().unwrap();
        assert_eq!(in_memory(), 180, "the history survives saving");
        save();
        assert_eq!(on_disk(), 180);
        assert_eq!(doc.undo_state().unwrap(), (2, 2), "saving adds no history steps");
    }
}

/// Objects that are on disk already are left out when saving again. That must not bring back their old versions
/// in memory.
#[test]
fn saved_changes_stay_visible() {
    for use_object_streams in [false, true] {
        let path = temp(if use_object_streams { "visible-objstm.pdf" } else { "visible.pdf" });
        sample().save_full(&path, &SaveOptions { use_object_streams, ..full_save() }, None).unwrap();
        let doc = Document::open(&path).unwrap();
        doc.enable_journal().unwrap();
        doc.operation("change", |d| {
            add_page(d);
            d.page_object(0)?.set("Rotate", &d.new_int(90)?)
        })
        .unwrap();
        doc.save_changes(&path, None).unwrap();
        let state = |d: &Document| {
            let pages = (0..d.page_count().unwrap()).map(|i| d.page_info(i).unwrap().rotate);
            let kids = d.trailer().unwrap().get("Root").unwrap().get("Pages").unwrap().get("Kids").unwrap();
            (pages.collect::<Vec<_>>(), kids.len())
        };
        let expected = (vec![90, 0], 2);
        for round in 0..3 {
            doc.operation("something else", |d| {
                d.page_object(1)?.set("Round", &d.add_object(&d.new_int(round)?)?) // a new object every time
            })
            .unwrap();
            doc.changes(&temp("visible.tmp"), None).unwrap();
            assert_eq!(state(&doc), expected, "after a copy, round {round}");
            doc.save_changes(&path, None).unwrap();
            assert_eq!(state(&doc), expected, "after saving, round {round}");
        }
        doc.operation("add page", |d| {
            add_page(d);
            Ok(())
        })
        .unwrap();
        doc.save_changes(&path, None).unwrap();
        assert_eq!(state(&Document::open(&path).unwrap()), (vec![90, 0, 0], 3));
    }
}

#[test]
fn unsaved_changes_open_as_an_independent_copy() {
    let path = temp("copy.pdf");
    sample().save_full(&path, &SaveOptions { use_object_streams: true, ..full_save() }, None).unwrap();
    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    doc.operation("add page", |d| {
        add_page(d);
        Ok(())
    })
    .unwrap();

    let file_len = doc.info().unwrap().file_size;
    let changes = doc.changes(&temp("copy.tmp"), None).unwrap();
    let copy = Document::open_with_changes(Some(&path), file_len, &changes).unwrap();
    assert_eq!(copy.page_count().unwrap(), 2);
    let target = temp("copy-full.pdf");
    copy.save_full(&target, &full_save(), None).unwrap();
    assert_eq!(Document::open(&target).unwrap().page_count().unwrap(), 2);

    // Neither the file nor the original document noticed.
    assert_eq!(Document::open(&path).unwrap().page_count().unwrap(), 1);
    doc.undo().unwrap();
    assert_eq!((doc.page_count().unwrap(), doc.has_changes().unwrap()), (1, false));
    doc.redo().unwrap();
    doc.save_changes(&path, None).unwrap();
    assert_eq!(Document::open(&path).unwrap().page_count().unwrap(), 2);
}

#[test]
fn failed_append_leaves_the_file_alone() {
    let path = temp("conflict.pdf");
    sample().save_full(&path, &full_save(), None).unwrap();
    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    doc.operation("rotate", |d| d.page_object(0)?.set("Rotate", &d.new_int(90)?)).unwrap();

    // Cancelled in the middle.
    let before = std::fs::read(&path).unwrap();
    let progress = SaveProgress::default();
    progress.cancel();
    assert!(doc.save_changes(&path, Some(&progress)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Another program changed the file.
    let mut changed = before.clone();
    changed.extend_from_slice(b"% changed\n");
    std::fs::write(&path, &changed).unwrap();
    let error = doc.save_changes(&path, None).unwrap_err();
    assert!(error.message.contains("changed by another program"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), changed);

    // After the obstacle is gone the same changes can be saved.
    std::fs::write(&path, &before).unwrap();
    doc.save_changes(&path, None).unwrap();
    assert_eq!(Document::open(&path).unwrap().page_info(0).unwrap().rotate, 90);
}

#[test]
fn passwords_work() {
    let path = temp("secret.pdf");
    let encryption = Encryption::Aes256 { user_password: "пароль".into(), owner_password: "owner".into() };
    sample().save_full(&path, &SaveOptions { encryption, ..full_save() }, None).unwrap();
    let doc = Document::open(&path).unwrap();
    assert!(doc.needs_password());
    assert!(!doc.authenticate("wrong").unwrap());
    assert!(doc.authenticate("пароль").unwrap());
    assert_eq!(doc.page_text(0, None).unwrap().chars.len(), 5);

    // Appended objects are encrypted with the same key.
    doc.enable_journal().unwrap();
    doc.operation("add page", |d| {
        add_page(d);
        Ok(())
    })
    .unwrap();
    doc.save_changes(&path, None).unwrap();
    let doc = Document::open(&path).unwrap();
    assert!(doc.authenticate("пароль").unwrap());
    assert_eq!(doc.page_text(1, None).unwrap().chars.len(), 5);
}
