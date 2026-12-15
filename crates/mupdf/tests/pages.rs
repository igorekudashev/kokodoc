//! Removing, moving, inserting and joining pages.

mod common;

use common::{full_save, raw_pdf, temp};
use kokodoc_mupdf::{Document, LIST_ANNOTS, Result};

/// Four pages below two branches of the page tree. Page N says "<name>-N"; the text "hidden" lies on a layer
/// that is switched off. Pages 3 and 4 inherit a rotation.
fn book(name: &str) -> Document {
    let page = |n: usize, branch: usize, extra: &str| {
        format!("<</Type/Page/Parent {branch} 0 R/Contents {} 0 R/Resources 20 0 R{extra}>>", 13 + n)
    };
    let content = |n: usize| {
        let text =
            format!("BT /F 24 Tf 72 700 Td ({name}-{n}) Tj ET /OC /L BDC BT /F 24 Tf 72 100 Td (hidden) Tj ET EMC");
        format!("<</Length {}>>stream\n{text}\nendstream", text.len())
    };
    raw_pdf(&[
        "<</Type/Catalog/Pages 2 0 R/Outlines 5 0 R/AcroForm<</Fields[18 0 R]/DA(/Helv 0 Tf 0 g)\
         /DR<</Font<</Helv 19 0 R>>>>>>/OCProperties<</OCGs[21 0 R]/D<</OFF[21 0 R]/Order[21 0 R]>>>>\
         /Names<</Dests<</Names[(end)[13 0 R/XYZ 0 700 0]]>>>>/PageLabels<</Nums[0<</S/r>>2<</S/D>>]>>>>"
            .into(),
        "<</Type/Pages/Count 4/Kids[3 0 R 4 0 R]/MediaBox[0 0 595 842]>>".into(),
        "<</Type/Pages/Parent 2 0 R/Count 2/Kids[10 0 R 11 0 R]>>".into(),
        "<</Type/Pages/Parent 2 0 R/Count 2/Kids[12 0 R 13 0 R]/Rotate 90>>".into(),
        "<</Type/Outlines/First 6 0 R/Last 7 0 R/Count 2>>".into(),
        "<</Title(Start)/Parent 5 0 R/Next 7 0 R/Dest[10 0 R/Fit]>>".into(),
        "<</Title(Part)/Parent 5 0 R/Prev 6 0 R/Dest[11 0 R/Fit]/First 8 0 R/Last 9 0 R/Count -2>>".into(),
        "<</Title(Middle)/Parent 7 0 R/Next 9 0 R/A<</S/GoTo/D[12 0 R/Fit]>>>>".into(),
        "<</Title(End)/Parent 7 0 R/Prev 8 0 R/Dest(end)>>".into(),
        page(1, 3, "/Annots[18 0 R 22 0 R]"),
        page(2, 3, ""),
        page(3, 4, ""),
        page(4, 4, ""),
        content(1),
        content(2),
        content(3),
        content(4),
        "<</Type/Annot/Subtype/Widget/FT/Tx/T(name)/V(value)/Rect[72 500 200 520]/P 10 0 R>>".into(),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".into(),
        "<</Font<</F 19 0 R>>/Properties<</L 21 0 R>>>>".into(),
        "<</Type/OCG/Name(Layer)>>".into(),
        "<</Type/Annot/Subtype/Link/Rect[72 600 200 620]/Dest(end)>>".into(),
    ])
}

/// Text and rotation of every page.
fn pages(doc: &Document) -> Vec<String> {
    (0..doc.page_count().unwrap())
        .map(|i| {
            let text: String = doc.page_text(i, None).unwrap().chars.iter().map(|c| c.c).collect();
            let rotate = doc.page_info(i).unwrap().rotate;
            if rotate == 0 { text } else { format!("{text}@{rotate}") }
        })
        .collect()
}

fn outline(doc: &Document) -> Vec<String> {
    doc.outline()
        .unwrap()
        .iter()
        .map(|o| format!("{}{}>{}", "+".repeat(o.depth), o.title, o.page.map_or(-1, |p| p as i32)))
        .collect()
}

fn field_names(doc: &Document) -> Vec<String> {
    let root = doc.trailer().unwrap().get("Root").unwrap();
    let Some(fields) = root.get("AcroForm").and_then(|f| f.get("Fields")) else { return Vec::new() };
    (0..fields.len())
        .map(|i| String::from_utf8(fields.at(i).unwrap().get("T").unwrap().as_bytes().unwrap().to_vec()).unwrap())
        .collect()
}

fn labels(doc: &Document) -> String {
    let root = doc.trailer().unwrap().get("Root").unwrap();
    root.get("PageLabels").unwrap().get("Nums").unwrap().print().replace(' ', "")
}

/// The document as a file, opened with undo history.
fn opened(name: &str, file: &str) -> (Document, std::path::PathBuf) {
    let path = temp(file);
    book(name).save_full(&path, &full_save(), None).unwrap();
    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    (doc, path)
}

const ALL: [&str; 4] = ["A-1", "A-2", "A-3@90", "A-4@90"];
const OUTLINE: [&str; 4] = ["Start>0", "Part>1", "+Middle>2", "+End>3"];

#[test]
fn removing_pages_takes_bookmarks_fields_and_labels_along() {
    let (doc, _) = opened("A", "remove.pdf");
    assert_eq!((pages(&doc), outline(&doc)), (ALL.map(String::from).into(), OUTLINE.map(String::from).into()));
    let before = labels(&doc);

    doc.operation("remove", |d| d.remove_pages(&[true, true, false, true])).unwrap();
    assert_eq!(pages(&doc), ["A-3@90"]);
    assert_eq!(outline(&doc), ["Part>-1", "+Middle>0"], "a heading stays as long as something is below it");
    assert_eq!(field_names(&doc), [""; 0]);
    assert_eq!(labels(&doc), "[0<</S/D>>]", "the roman part is gone");

    doc.undo().unwrap();
    assert_eq!((pages(&doc), outline(&doc)), (ALL.map(String::from).into(), OUTLINE.map(String::from).into()));
    assert_eq!((labels(&doc), field_names(&doc)), (before, vec!["name".into()]));
}

#[test]
fn moved_pages_keep_what_they_inherit() {
    let (doc, path) = opened("A", "move.pdf");
    doc.operation("move", |d| d.move_pages(&[false, false, true, false], 0)).unwrap();
    assert_eq!(pages(&doc), ["A-3@90", "A-1", "A-2", "A-4@90"]);
    assert_eq!(outline(&doc), ["Start>1", "Part>2", "+Middle>0", "+End>3"], "bookmarks follow their pages");

    // Both ends at once, and a whole branch becomes empty.
    doc.operation("move", |d| d.move_pages(&[true, false, false, true], 2)).unwrap();
    assert_eq!(pages(&doc), ["A-1", "A-3@90", "A-4@90", "A-2"]);
    doc.save_changes(&path, None).unwrap();
    assert_eq!(pages(&Document::open(&path).unwrap()), ["A-1", "A-3@90", "A-4@90", "A-2"]);

    doc.undo().unwrap();
    doc.undo().unwrap();
    assert_eq!((pages(&doc), outline(&doc)), (ALL.map(String::from).into(), OUTLINE.map(String::from).into()));
}

#[test]
fn copied_pages_bring_everything_along() {
    for attached in [false, true] {
        let (doc, path) = opened("A", if attached { "join-attached.pdf" } else { "join.pdf" });
        let other_path = temp(if attached { "other-attached.pdf" } else { "other.pdf" });
        book("B").save_full(&other_path, &full_save(), None).unwrap();
        let other = Document::open(&other_path).unwrap();

        let base = if attached { doc.attach_file(&other_path, true).unwrap() } else { None };
        assert_eq!(base.is_some(), attached);
        doc.operation("join", |d| d.copy_pages(2, &other, base, &[0, 1, 2, 3], "Other")).unwrap();
        drop(other);

        let expected = ["A-1", "A-2", "B-1", "B-2", "B-3@90", "B-4@90", "A-3@90", "A-4@90"];
        let check = |d: &Document| {
            assert_eq!(pages(d), expected, "hidden layers stay hidden");
            assert_eq!(
                outline(d),
                ["Start>0", "Part>1", "+Middle>6", "+End>7", "Other>2", "+Start>2", "+Part>3", "++Middle>4", "++End>5"]
            );
            assert_eq!(field_names(d), ["name", "name_2"], "two forms stay two forms");
            assert_eq!(d.page_links(0).unwrap()[0].page.unwrap().0, 7);
            assert_eq!(d.page_links(2).unwrap()[0].page.unwrap().0, 5, "links lead to the copied page");
            assert!(d.page_list(2, LIST_ANNOTS, None).is_ok());
        };
        check(&doc);

        doc.undo().unwrap();
        assert_eq!((pages(&doc), outline(&doc)), (ALL.map(String::from).into(), OUTLINE.map(String::from).into()));
        doc.redo().unwrap();
        check(&doc);

        assert_eq!(doc.has_attached_files(), attached);
        if attached {
            assert!(std::fs::write(&other_path, "x").is_err(), "nobody can change a file that is still needed");
        }
        doc.save_changes(&path, None).unwrap();
        assert!(!doc.has_attached_files());
        std::fs::write(&other_path, "other contents").unwrap();
        check(&doc);
        check(&Document::open(&path).unwrap());
        assert!(!doc.has_changes().unwrap());
    }
}

#[test]
fn some_pages_bring_only_their_bookmarks() {
    let (doc, _) = opened("A", "some.pdf");
    let other = book("B");
    doc.operation("join", |d| d.copy_pages(4, &other, None, &[2], "Other")).unwrap();
    assert_eq!(pages(&doc)[4], "B-3@90");
    assert_eq!(outline(&doc)[4..], ["Other>4", "+Part>-1", "++Middle>4"]);
    assert_eq!(field_names(&doc), ["name"], "the field is on another page");
    assert!(doc.has_changes().unwrap());
}

#[test]
fn a_complete_save_forgets_removed_pages() {
    let plain = kokodoc_mupdf::SaveOptions { garbage: 2, compress: false, ..full_save() };
    let (path, target) = (temp("forget.pdf"), temp("forgotten.pdf"));
    book("A").save_full(&path, &plain, None).unwrap();
    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    let file_len = doc.info().unwrap().file_size;
    // The link on page 1 still leads to page 4.
    doc.operation("remove", |d| d.remove_pages(&[false, false, false, true])).unwrap();
    let changes = doc.changes(&temp("forget.tmp"), None).unwrap();

    let copy = Document::open_with_changes(Some(&path), file_len, &changes).unwrap();
    copy.forget_removed_pages().unwrap();
    copy.save_full(&target, &plain, None).unwrap();
    let data = std::fs::read(&target).unwrap();
    let holds = |text: &str| data.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(holds("A-1") && holds("A-3"));
    assert!(!holds("A-4"), "the contents of a deleted page are still in the file");
    assert_eq!(pages(&Document::open(&target).unwrap()), ["A-1", "A-2", "A-3@90"]);
}

/// A page without a rotation of its own must not take over that of its new neighbours.
#[test]
fn pages_do_not_inherit_from_new_neighbours() {
    let (doc, _) = opened("A", "shield.pdf");
    doc.operation("move", |d| d.move_pages(&[true, false, false, false], 4)).unwrap();
    assert_eq!(pages(&doc), ["A-2", "A-3@90", "A-4@90", "A-1"]);
    doc.operation("insert", |d| {
        let page = d.new_dict()?;
        page.set("Type", &d.new_name("Page")?)?;
        d.insert_pages(2, &[d.add_object(&page)?])
    })
    .unwrap();
    assert_eq!(pages(&doc), ["A-2", "A-3@90", "", "A-4@90", "A-1"]);
}

#[test]
fn a_new_document_is_put_together_from_files() -> Result<()> {
    let first = temp("first.pdf");
    book("B").save_full(&first, &full_save(), None)?;
    let doc = Document::create()?;
    assert_eq!(doc.page_count()?, 0);
    doc.enable_journal()?;
    doc.operation("join", |d| {
        let other = Document::open(&first)?;
        let base = d.attach_file(&first, true)?;
        d.copy_pages(0, &other, base, &[0, 1, 2, 3], "first")?;
        d.copy_pages(4, &book("C"), None, &[0, 1], "second")
    })?;
    let expected = ["B-1", "B-2", "B-3@90", "B-4@90", "C-1", "C-2"];
    assert_eq!(pages(&doc), expected);

    // Saved through a copy, like every complete save.
    let changes = doc.changes(&temp("new.tmp"), None)?;
    let copy = Document::open_with_changes(None, doc.info()?.file_size, &changes)?;
    let target = temp("new.pdf");
    copy.save_full(&target, &full_save(), None)?;
    let saved = Document::open(&target)?;
    assert_eq!(pages(&saved), expected);
    assert_eq!(outline(&saved)[0], "first>0");
    assert_eq!(field_names(&saved), ["name", "name_2"]);
    Ok(())
}

/// Long contents, also ones that are longer than the whole document they are inserted into.
#[test]
fn long_contents_arrive_complete() {
    let content = |n: usize| format!("{}BT /F1 9 Tf 10 10 Td (end) Tj ET", "% filler to make this long\n".repeat(n));
    for length in [50, 100, 20_000] {
        let (path, other_path) = (temp("long.pdf"), temp("long-other.pdf"));
        common::sample().save_full(&path, &full_save(), None).unwrap();
        let other = common::sample();
        let page = other.page_object(0).unwrap();
        let text = content(length);
        page.set("Contents", &other.add_stream(text.as_bytes(), None, false).unwrap()).unwrap();
        let plain = kokodoc_mupdf::SaveOptions { compress: false, ..full_save() };
        other.save_full(&other_path, &plain, None).unwrap();

        let doc = Document::open(&path).unwrap();
        doc.enable_journal().unwrap();
        let other = Document::open(&other_path).unwrap();
        let base = doc.attach_file(&other_path, true).unwrap();
        assert!(base.is_some());
        doc.operation("join", |d| d.copy_pages(1, &other, base, &[0], "Other")).unwrap();
        let read = |d: &Document| d.page_object(1).unwrap().get("Contents").unwrap().stream().unwrap();
        assert!(read(&doc) == text.as_bytes(), "before saving: {} of {}", read(&doc).len(), text.len());
        doc.save_changes(&path, None).unwrap();
        let saved = read(&Document::open(&path).unwrap());
        assert!(saved == text.as_bytes(), "after saving: {} of {}", saved.len(), text.len());
        assert!(read(&doc) == text.as_bytes());
    }
}

/// Every change used to walk through all earlier ones of the same operation.
#[test]
fn large_operations_stay_fast() {
    let doc = common::sample();
    for _ in 0..12 {
        let n = doc.page_count().unwrap();
        let copies = book("B");
        doc.copy_pages(n, &copies, None, &[0, 1, 2, 3].repeat(64), "more").unwrap();
    }
    let path = temp("many.pdf");
    doc.save_full(&path, &kokodoc_mupdf::SaveOptions { garbage: 2, ..full_save() }, None).unwrap();
    let many = Document::open(&path).unwrap();
    let doc = Document::open(&path).unwrap();
    doc.enable_journal().unwrap();
    let count = doc.page_count().unwrap();
    assert_eq!(count, 3073);
    let started = std::time::Instant::now();
    doc.operation("join", |d| d.copy_pages(0, &many, None, &(0..count).collect::<Vec<_>>(), "twice")).unwrap();
    doc.operation("turn", |d| (0..count * 2).try_for_each(|i| d.page_object(i)?.set("Rotate", &d.new_int(180)?)))
        .unwrap();
    doc.undo().unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.page_count().unwrap(), count);
    assert!(started.elapsed().as_secs() < 5, "took {:?}", started.elapsed());
}
