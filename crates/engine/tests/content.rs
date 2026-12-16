//! Changing what is on a page, the way the interface does it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{Opened, build, save, temp};
use kokodoc_engine::content::Align;
use kokodoc_engine::images::PictureSource;
use kokodoc_engine::objects::{
    Draft, EditChar, Grouping, JoinError, LineId, PageObjects, Shape, Text, TextEdit, TextTarget,
};
use kokodoc_engine::pages::{Layers, PageKey, Thing};
use kokodoc_engine::pdf::sysfont::system_fonts;
use kokodoc_engine::pdf::{Document, Matrix, Point};
use kokodoc_engine::session::{Action, Notice};

const PARAGRAPH: [&str; 4] = [
    "The quick brown fox jumps over the lazy dog and runs away from",
    "the village, because nobody there wants to feed a fox any more.",
    "Later it comes back at night and finds an open door in front of",
    "the old house.",
];

/// An upright page with a paragraph, and one whose content turns the axes around like Chrome does and is
/// rotated by a quarter.
fn sample(name: &str) -> PathBuf {
    let path = temp(name);
    let lines = |top: f32, step: f32| {
        let line = |(i, l): (usize, &&str)| format!("1 0 0 1 72 {} Tm ({l}) Tj ", top + step * i as f32);
        PARAGRAPH.iter().enumerate().map(line).collect::<String>()
    };
    let plain = format!("0 g BT /F1 12 Tf {} ET", lines(700.0, -14.4));
    let turned =
        format!("1 0 0 -1 0 842 cm 0 0 595 842 re W n 0 g BT /F1 12 Tf 1 0 0 -1 72 100 Tm ({}) Tj ET", PARAGRAPH[0]);
    let doc = build(&[([595.0, 842.0], plain), ([595.0, 842.0], turned)]);
    doc.page_object(1).unwrap().set("Rotate", &doc.new_int(90).unwrap()).unwrap();
    save(&doc, &path, None);
    path
}

fn objects(doc: &Opened, page: usize, grouping: Grouping) -> (PageKey, Arc<PageObjects>) {
    let key = doc.session.status().pages.entries[page].key;
    let mut found = None;
    doc.wait("the objects of a page", |_| doc.session.page_objects(key, grouping).is_some());
    found = doc.session.page_objects(key, grouping).or(found);
    (key, found.unwrap())
}

fn texts(doc: &Opened, page: usize) -> Vec<String> {
    objects(doc, page, Grouping::Paragraphs).1.texts.iter().map(|t| t.chars.iter().collect()).collect()
}

fn unchanged(text: &Text) -> Vec<EditChar> {
    let char = |(i, &c)| EditChar { c, keep: Some(i), like: Some(i), face: None, size: None, color: None };
    text.chars.iter().enumerate().map(char).collect()
}

fn typed(text: &str, like: Option<usize>) -> Vec<EditChar> {
    text.chars().map(|c| EditChar { c, keep: None, like, face: None, size: None, color: None }).collect()
}

fn shape() -> Shape {
    Shape { offset: Point::new(0.0, 0.0), align: Align::Left, left: 0.0, right: 0.0, wraps: false, pitch: 14.4 }
}

fn wait_draft(doc: &Opened, number: u64) -> Arc<Draft> {
    doc.wait("the draft", |_| doc.session.draft().is_some_and(|d| d.number == number));
    doc.session.draft().unwrap()
}

fn arial() -> usize {
    let face = system_fonts().find_in_family("Arial", false, false).unwrap();
    system_fonts().faces().iter().position(|f| std::ptr::eq(f, face)).unwrap()
}

#[test]
fn paragraphs_end_where_a_reader_sees_it() {
    let path = temp("content-blocks.pdf");
    let dots = |title: &str, count: usize, page: &str| format!("/F1 12 Tf ({title} {} {page}) Tj", ".".repeat(count));
    let rows = [
        "/F2 12 Tf (Foxes) Tj".to_owned(),
        format!("/F1 12 Tf ({}) Tj", PARAGRAPH[0]),
        format!("({}) Tj", PARAGRAPH[1]),
        "(Later it comes back at night and finds an open ) Tj /F2 12 Tf (door in front of) Tj".to_owned(),
        "(the old house.) Tj".to_owned(),
        dots("Chapter one", 80, "3"),
        dots("Chapter two", 79, "12"),
        "(1. First point) Tj".to_owned(),
        "(2. Second point) Tj".to_owned(),
    ];
    let line = |(i, row): (usize, &String)| format!("1 0 0 1 72 {} Tm {row} ", 700.0 - 14.4 * i as f32);
    let content = format!("BT {} ET", rows.iter().enumerate().map(line).collect::<String>());
    let doc = build(&[([595.0, 842.0], content)]);
    let name = |n: &str| doc.new_name(n).unwrap();
    let bold = [("Type", name("Font")), ("Subtype", name("Type1")), ("BaseFont", name("Helvetica-Bold"))];
    let fonts = doc.page_object(0).unwrap().get("Resources").unwrap().get("Font").unwrap();
    fonts.set("F2", &common::dict(&doc, &bold)).unwrap();
    save(&doc, &path, None);

    let found = texts(&Opened::file(&path), 0);
    let starts: Vec<&str> = found.iter().map(|t| &t[..t.len().min(11)]).collect();
    assert_eq!(starts, ["Foxes", "The quick b", "Chapter one", "Chapter two", "1. First po", "2. Second p"]);
    assert_eq!(found[1], PARAGRAPH.join(" "), "bold words stay in their paragraph");
}

#[test]
fn text_is_added_where_the_user_clicks() {
    let path = sample("content-new.pdf");
    let doc = Opened::file(&path);
    for page in 0..2 {
        let id = doc.ids()[page];
        let before = texts(&doc, page);
        let target = TextTarget::New { at: Point::new(200.0, 300.0) };
        let mut edit = TextEdit { page: id, target, chars: typed("Прив", None), shape: shape() };
        edit.chars.iter_mut().for_each(|c| (c.face, c.size, c.color) = (Some(arial()), Some(20.0), Some([200, 0, 0])));
        doc.session.draft_text(edit.clone(), 1);
        assert_eq!(wait_draft(&doc, 1).lines.len(), 1);
        // The next version replaces the first one.
        let mut more = typed("ет\nмир", None);
        more.iter_mut().for_each(|c| (c.face, c.size, c.color) = (Some(arial()), Some(20.0), Some([200, 0, 0])));
        edit.chars.extend(more);
        doc.session.draft_text(edit, 2);
        let draft = wait_draft(&doc, 2);
        assert_eq!((draft.lines.len(), draft.missing.len(), draft.problem.clone()), (2, 0, None));
        let first = &draft.lines[0];
        assert!((first.origin.x - 200.0).abs() < 0.1 && (first.origin.y - 300.0).abs() < 0.1, "{first:?}");
        assert!((first.dir.x - 1.0).abs() < 1e-4, "text stands upright, also on a turned page");
        assert!((draft.lines[1].origin.y - 314.4).abs() < 0.1);
        doc.session.finish_draft(true);
        let status = doc.wait("the step", |s| s.undo == Some(Action::AddText));
        assert!(status.modified && doc.session.draft().is_none());

        let found = objects(&doc, page, Grouping::Lines).1;
        let new = found.texts.iter().find(|t| t.chars.iter().collect::<String>() == "Привет").expect("the new text");
        assert_eq!((new.looks[0].family.as_str(), new.looks[0].size, new.looks[0].color), ("Arial", 20.0, [200, 0, 0]));
        assert!((new.lines[0].origin.x - 200.0).abs() < 0.1 && (new.lines[0].origin.y - 300.0).abs() < 0.1);
        doc.session.undo();
        doc.wait("undo", |s| s.undo.is_none());
        assert_eq!(texts(&doc, page), before);
        doc.session.redo();
        doc.session.undo();
        doc.wait("undo again", |s| s.redo.is_some());
    }
}

#[test]
fn a_paragraph_wraps_again_when_words_are_added() {
    let path = sample("content-paragraph.pdf");
    let doc = Opened::file(&path);
    let (key, found) = objects(&doc, 0, Grouping::Paragraphs);
    let [text] = &found.texts[..] else { panic!("one paragraph was expected, got {}", found.texts.len()) };
    assert_eq!((text.lines.len(), text.chars.iter().collect::<String>()), (4, PARAGRAPH.join(" ")));

    let target = TextTarget::Existing { key, grouping: Grouping::Paragraphs, index: 0 };
    let at = text.chars.iter().collect::<String>().find("village").unwrap();
    let mut chars = unchanged(text);
    chars.splice(at..at, typed("small quiet ", Some(at)));
    let edit = TextEdit { page: doc.ids()[0], target, chars, shape: text.shape };
    doc.session.draft_text(edit, 7);
    let draft = wait_draft(&doc, 7);
    let expected = PARAGRAPH.join(" ").replace("village", "small quiet village");
    let lines: Vec<&str> = draft.lines.iter().map(|l| expected[l.chars.clone()].trim()).collect();
    assert_eq!(lines[0], PARAGRAPH[0], "lines above the change stay");
    assert!(
        lines[1].starts_with("the small quiet village,") && lines[2].starts_with("any more. Later it"),
        "{lines:?}"
    );
    assert_eq!(draft.lines[1].origin, text.lines[1].origin);
    doc.session.finish_draft(true);
    doc.wait("the step", |s| s.undo == Some(Action::EditText));
    assert_eq!(texts(&doc, 0), std::slice::from_ref(&expected));

    doc.session.save();
    doc.wait("saving", |s| !s.modified);
    let saved = Document::open(&path).unwrap();
    let on_disk: String = saved.page_text(0, None).unwrap().chars.iter().map(|c| c.c).collect();
    assert!(on_disk.contains("small quiet village"), "{on_disk}");
}

/// Manual selection can take just a few rows of an automatically detected paragraph.
#[test]
fn picking_rows_in_any_order_does_not_change_the_document() {
    let path = sample("content-choose-rows.pdf");
    let doc = Opened::file(&path);
    let (key, found) = objects(&doc, 0, Grouping::Paragraphs);
    let row = |line| LineId { text: 0, line };
    let (target, text) = found.join_lines(key, &[row(2), row(1), row(2)]).unwrap();
    assert_eq!(text.chars.iter().collect::<String>(), PARAGRAPH[1..3].join(" "));
    assert_eq!(text.looks_of.len(), text.chars.len());
    assert_eq!(text.lines.len(), 2);
    for (i, line) in text.lines.iter().enumerate() {
        assert_eq!(line.origin, found.texts[0].lines[i + 1].origin);
        assert_eq!(line.edges.len(), line.chars.len() + 1);
    }
    let edit = TextEdit { page: doc.ids()[0], target, chars: unchanged(&text), shape: text.shape };
    doc.session.draft_text(edit, 1);
    let draft = wait_draft(&doc, 1);
    assert_eq!(draft.problem, None);
    assert_eq!(draft.lines.len(), 2);
    assert!(!doc.session.status().modified);
    doc.session.finish_draft(false);
    doc.settle();
    assert_eq!(doc.keys()[0], key);
    assert_eq!(doc.session.status().undo, None);
    assert_eq!(found.join_lines(key, &[row(9)]).unwrap_err(), JoinError::Missing);
    assert_eq!(found.join_lines(key, &[]).unwrap_err(), JoinError::Missing);
}

fn source_row(found: &PageObjects, name: &str) -> LineId {
    let text = found.texts.iter().position(|t| t.chars.iter().copied().eq(name.chars())).unwrap();
    LineId { text, line: 0 }
}

#[test]
fn chosen_rows_move_in_one_step_then_wrap_as_one_paragraph() {
    let path = temp("content-manual-paragraph.pdf");
    let content = "BT /F1 14 Tf 1 0 0 1 72 700 Tm (North star) Tj 1 0 0 1 72 680 Tm (South sea) Tj
        1 0 0 1 72 660 Tm (West hill) Tj 1 0 0 1 72 570 Tm (Unrelated) Tj ET";
    save(&build(&[([595.0, 842.0], content.into())]), &path, None);
    let doc = Opened::file(&path);
    let (key, found) = objects(&doc, 0, Grouping::Lines);
    let names = ["North star", "South sea", "West hill", "Unrelated"];
    let rows = names.map(|name| source_row(&found, name));
    let (target, text) = found.join_lines(key, &[rows[2], rows[0], rows[1]]).unwrap();
    assert_eq!(text.chars.iter().collect::<String>(), "North star South sea West hill");
    assert!(text.shape.wraps);
    assert!((text.shape.pitch - 20.0).abs() < 0.01);
    let delta = Point::new(30.0, 10.0);
    let shape = Shape { offset: delta, ..text.shape };
    let page = doc.ids()[0];
    let edit = TextEdit { page, target: target.clone(), chars: unchanged(&text), shape };
    doc.session.change_text(edit);
    doc.settle();
    let (after, moved) = objects(&doc, 0, Grouping::Lines);
    assert_ne!(after, key);
    for (i, name) in names.iter().enumerate() {
        let start = found.texts[rows[i].text].lines[0].origin;
        let end = moved.texts[source_row(&moved, name).text].lines[0].origin;
        let shift = if i == 3 { Point::default() } else { delta };
        assert!((end.x - start.x - shift.x).abs() < 0.01 && (end.y - start.y - shift.y).abs() < 0.01, "{name}");
    }
    doc.session.undo();
    doc.settle();
    assert_eq!(doc.keys()[0], key);
    assert_eq!(doc.session.status().undo, None);
    doc.session.redo();
    doc.settle();
    assert_eq!(doc.keys()[0], after);
    doc.session.undo();
    doc.settle();
    let edit = TextEdit { page, target, chars: typed("Days and sun and rain", Some(0)), shape: text.shape };
    doc.session.draft_text(edit, 9);
    let draft = wait_draft(&doc, 9);
    assert_eq!(draft.problem, None);
    assert!(draft.lines.len() >= 2);
    doc.session.finish_draft(true);
    doc.settle();
    assert_eq!(doc.session.status().undo, Some(Action::EditText));
    doc.session.save();
    doc.settle();
    let saved = Opened::file(&path);
    let (_, found) = objects(&saved, 0, Grouping::Lines);
    let words: Vec<String> = found.texts.iter().map(|t| t.chars.iter().collect()).collect();
    assert_eq!(
        words.join(" ").split_whitespace().collect::<Vec<_>>(),
        ["Days", "and", "sun", "and", "rain", "Unrelated"]
    );
}

#[test]
fn manual_rows_preserve_hyphens_and_reject_columns_and_mixed_directions() {
    let path = temp("content-row-direction.pdf");
    let content = "BT /F1 12 Tf 1 0 0 1 72 700 Tm (part-) Tj 1 0 0 1 72 684 Tm (two) Tj
        1 0 0 1 300 700 Tm (other) Tj 0 1 -1 0 360 540 Tm (vertical) Tj ET";
    save(&build(&[([595.0, 842.0], content.into())]), &path, None);
    let doc = Opened::file(&path);
    let (key, found) = objects(&doc, 0, Grouping::Lines);
    let [a, b, c, d] = ["part-", "two", "other", "vertical"].map(|s| source_row(&found, s));
    let (_, text) = found.join_lines(key, &[b, a]).unwrap();
    assert_eq!(text.chars.iter().collect::<String>(), "part-two");
    assert_eq!(found.join_lines(key, &[a, c]).unwrap_err(), JoinError::SameBaseline);
    assert_eq!(found.join_lines(key, &[a, d]).unwrap_err(), JoinError::DifferentDirection);
}

#[test]
fn an_abandoned_text_leaves_no_trace() {
    let path = sample("content-abandoned.pdf");
    let doc = Opened::file(&path);
    let keys = doc.keys();
    let target = TextTarget::New { at: Point::new(100.0, 400.0) };
    for number in 1..200 {
        let chars = typed(&"слово ".repeat(number), None);
        let edit = TextEdit { page: doc.ids()[0], target: target.clone(), chars, shape: shape() };
        doc.session.draft_text(edit, number as u64);
    }
    // Versions that were overtaken are skipped.
    wait_draft(&doc, 199);
    assert!(doc.session.status().modified);
    doc.session.finish_draft(false);
    let status = doc.wait("the end", |s| !s.modified);
    assert_eq!((status.undo, doc.keys()), (None, keys));
    assert_eq!(texts(&doc, 0), [PARAGRAPH.join(" ")]);
}

/// Draws a page that consists of two layers the way the window does: the page below, then the thing above it.
fn draw_layers(doc: &Opened, layers: &Layers) -> Vec<u8> {
    let mut page = doc.draw_key(layers.below, [595, 842], 1.0);
    for (below, above) in page.chunks_mut(4).zip(doc.draw_key(layers.above, [595, 842], 1.0).chunks(4)) {
        let rest = 255 - u32::from(above[3]);
        (0..3).for_each(|i| below[i] = (u32::from(above[i]) + (u32::from(below[i]) * rest + 127) / 255) as u8);
    }
    page
}

/// A large page is not drawn again for every letter: the text that is being changed is lifted off it. What is shown
/// meanwhile has to look like the page that is there in the end.
#[test]
fn texts_are_lifted_off_large_pages() {
    let path = temp("content-drawing.pdf");
    let mut content = String::from("0.6 G 0.3 w\n");
    for n in 0..16_000 {
        let (x, y) = ((n % 160) as f32 * 3.7, (n / 160) as f32 * 8.3);
        content += &format!("{x} {y} m {} {} l S\n", x + 3.0, y + 6.0);
    }
    content += "0 g BT /F1 12 Tf 1 0 0 1 72 500 Tm (A label) Tj 0 -14 Td (of the drawing) Tj ET";
    save(&build(&[([595.0, 842.0], content)]), &path, None);
    let doc = Opened::file(&path);
    let before = doc.draw_scaled(0, 1.0);
    let (key, objects) = objects(&doc, 0, Grouping::Lines);
    let first = objects.texts.iter().position(|t| t.chars.iter().collect::<String>() == "A label").unwrap();
    let entry = |doc: &Opened| doc.session.status().pages.entries[0];
    // Colors may differ a little where half-transparent edges of letters are put on the page.
    let differ = |a: &[u8], b: &[u8]| {
        let is_other = |(a, b): (&[u8], &[u8])| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 2);
        let pixels = a.chunks(4).zip(b.chunks(4)).enumerate().filter(|(_, pair)| is_other(*pair));
        pixels.map(|(i, _)| Point::new((i % 595) as f32 + 0.5, (i / 595) as f32 + 0.5)).collect::<Vec<_>>()
    };

    let existing = TextTarget::Existing { key, grouping: Grouping::Lines, index: first };
    let new = TextTarget::New { at: Point::new(300.0, 200.0) };
    for (target, thing, like, text) in [
        (existing, Thing::Text(first), Some(0), unchanged(&objects.texts[first])),
        (new, Thing::NewText, None, Vec::new()),
    ] {
        // Before anything has changed, the text is lifted already, and the document is still unmodified.
        let shape = if like.is_some() { objects.texts[first].shape } else { shape() };
        let page = entry(&doc).id;
        let edit = TextEdit { page, target: target.clone(), chars: text.clone(), shape };
        doc.session.draft_text(edit, 1);
        wait_draft(&doc, 1);
        let layers = entry(&doc).layers.expect("the text is lifted off the page");
        assert_eq!((layers.original, layers.thing), (key, thing));
        assert_eq!(layers.below == key, like.is_none(), "nothing has to be removed for new text");
        assert!(differ(&before, &draw_layers(&doc, &layers)).is_empty(), "the page looks as before");
        assert!(!doc.session.status().modified);

        for (number, word) in ["x", " in red", " Ж"].into_iter().enumerate() {
            let (mut chars, mut shape) = ([text.clone(), typed(word, like)].concat(), shape);
            for c in chars.iter_mut().filter(|c| c.keep.is_none()) {
                (c.color, c.face, c.size) = (Some([200, 0, 0]), Some(arial()), Some(20.0));
            }
            shape.offset = Point::new(30.0 * number as f32, 7.0);
            doc.session.draft_text(TextEdit { page, target: target.clone(), chars, shape }, number as u64 + 2);
            wait_draft(&doc, number as u64 + 2);
            let next = entry(&doc).layers.expect("the text stays lifted");
            assert_eq!((next.below, next.hole), (layers.below, layers.hole), "the page below is drawn only once");
            assert_eq!(next.place, Matrix::translate(shape.offset.x, shape.offset.y));
            let shown = draw_layers(&doc, &next);
            let changed = differ(&before, &shown);
            let expected = |p: &Point| next.area.contains(*p) || next.hole.contains(*p);
            assert!(changed.len() > 20 && changed.iter().all(expected), "{word}: {next:?}");
            // The document itself has the same change, though letters that touch may cover each other the other way round.
            assert!(differ(&shown, &doc.draw_scaled(0, 1.0)).len() < 10, "{word}: the page really looks different");
        }
        let last = doc.draw_scaled(0, 1.0);
        doc.session.finish_draft(true);
        doc.settle();
        assert!(entry(&doc).layers.is_none() && entry(&doc).key != key);
        assert!(differ(&last, &doc.draw_scaled(0, 1.0)).is_empty(), "the page looks different in the end");
        doc.session.undo();
        doc.settle();
        assert_eq!(entry(&doc).key, key);
    }

    // Taking hold of something without changing it leaves no trace.
    let chars = unchanged(&objects.texts[first]);
    let target = TextTarget::Existing { key, grouping: Grouping::Lines, index: first };
    let edit = TextEdit { page: entry(&doc).id, target, chars, shape: objects.texts[first].shape };
    doc.session.draft_text(edit, 1);
    wait_draft(&doc, 1);
    doc.session.finish_draft(true);
    doc.settle();
    assert_eq!((entry(&doc).key, doc.session.status().undo), (key, None));
}

fn picture(name: &str) -> PictureSource {
    PictureSource::File(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(name))
}

/// Colour of the page at a point in view space.
fn color_at(doc: &Opened, page: usize, x: f32, y: f32) -> [u8; 3] {
    let width = doc.session.status().pages.entries[page].width as u32 / 4;
    let rgba = doc.draw(page);
    let at = ((y / 4.0) as u32 * width + (x / 4.0) as u32) as usize * 4;
    rgba[at..at + 3].try_into().unwrap()
}

fn is_like(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(&b).all(|(a, b)| a.abs_diff(*b) < 30)
}

const RED: [u8; 3] = [220, 30, 30];
const BLUE: [u8; 3] = [30, 60, 220];
const GREEN: [u8; 3] = [0, 160, 0];
const WHITE: [u8; 3] = [255; 3];

/// Diagram test data: a soft-masked shadow, a tagged face and an independent caption.
/// The same image occurs twice. The second face inherits the first one's colour and line width.
fn diagram(name: &str, mask: bool, path: &str, border: &str) -> PathBuf {
    let dst = temp(name);
    let mut content = "0.5 G 1 w 1 800 m 1 810 l S\n".repeat(16_000);
    let panel = format!(
        "/Artifact BMC q 0 0 595 842 re W* n 120 0 0 50 40 692 cm /Sh Do Q EMC
        /P <</MCID 3>> BDC {path} f* 2 J 0 j 2 M {border} S EMC "
    );
    content += "1 0 0 rg 0.3 G 0.25 w ";
    content += &panel;
    content += "q 1 0 0 1 220 0 cm ";
    content += &panel;
    content += "Q 10 10 20 20 re f 0 g BT /F1 12 Tf 1 0 0 1 52 716 Tm (Caption) Tj ET";
    let doc = build(&[([595.0, 842.0], content)]);
    let dict = common::dict(
        &doc,
        &[
            ("Type", doc.new_name("XObject").unwrap()),
            ("Subtype", doc.new_name("Image").unwrap()),
            ("Width", doc.new_int(1).unwrap()),
            ("Height", doc.new_int(1).unwrap()),
            ("BitsPerComponent", doc.new_int(8).unwrap()),
            ("ColorSpace", doc.new_name("DeviceGray").unwrap()),
        ],
    );
    if mask {
        let alpha = doc.add_stream(&[80], Some(&dict.copy().unwrap()), false).unwrap();
        dict.set("SMask", &alpha).unwrap();
    }
    let shadow = doc.add_stream(&[100], Some(&dict), false).unwrap();
    let xobjects = common::dict(&doc, &[("Sh", shadow)]);
    doc.page_object(0).unwrap().get("Resources").unwrap().set("XObject", &xobjects).unwrap();
    save(&doc, &dst, None);
    dst
}

#[test]
fn diagram_face_moves_with_its_shadow_and_survives_saving() {
    let rect = "43 697 113 43 re";
    let path = diagram("content-shadow.pdf", true, rect, rect);
    let doc = Opened::file(&path);
    let before = doc.draw_scaled(0, 1.0);
    let (key, found) = objects(&doc, 0, Grouping::Lines);
    let page = doc.ids()[0];
    let place = found.pictures[0].matrix.then(&Matrix::translate(0.0, 120.0));
    doc.session.draft_picture(page, key, 0, place, 1);
    assert_eq!(wait_draft(&doc, 1).problem, None);
    let layers = doc.session.status().pages.entries[0].layers.expect("separate drag preview");
    let preview = draw_layers(&doc, &layers);
    let pixel = |pixels: &[u8], x: usize, y: usize| -> [u8; 3] {
        let start = 4 * (595 * y + x);
        pixels[start..start + 3].try_into().unwrap()
    };
    let red = [255, 0, 0];
    assert_eq!(pixel(&preview, 90, 235), red);
    assert_eq!(pixel(&preview, 90, 115), WHITE);
    doc.session.finish_draft(true);
    doc.settle();
    let moved = doc.draw_scaled(0, 1.0);
    assert_eq!(pixel(&moved, 90, 235), red);
    assert_eq!(pixel(&moved, 90, 115), WHITE);
    assert_eq!(pixel(&moved, 300, 115), red);
    assert_eq!(pixel(&moved, 20, 822), red);
    for y in 0..842 {
        for x in 0..595 {
            if !(38..162).contains(&x) || !((98..152).contains(&y) || (218..272).contains(&y)) {
                assert_eq!(pixel(&before, x, y), pixel(&moved, x, y), "outside the changed block at {x},{y}");
            }
        }
    }
    doc.session.undo();
    doc.settle();
    assert_eq!(doc.keys()[0], key);
    assert_eq!(doc.draw_scaled(0, 1.0), before);
    doc.session.redo();
    doc.session.save();
    doc.settle();
    let reopened = Opened::file(&path);
    assert_eq!(reopened.draw_scaled(0, 1.0), moved);
    let (key, found) = objects(&reopened, 0, Grouping::Lines);
    assert_eq!(found.texts[0].lines[0].origin, Point::new(52.0, 126.0));
    let place = found.pictures[0].matrix.then(&Matrix::translate(150.0, 0.0));
    reopened.session.place_picture(reopened.ids()[0], key, 0, place);
    reopened.settle();
    let img = reopened.draw_scaled(0, 1.0);
    assert_eq!(pixel(&img, 90, 235), WHITE);
    assert_eq!(pixel(&img, 240, 235), red);
    reopened.session.remove_picture(reopened.ids()[0], reopened.keys()[0], 0);
    reopened.settle();
    let img = reopened.draw_scaled(0, 1.0);
    assert_eq!(pixel(&img, 240, 235), WHITE);
    assert_eq!(pixel(&img, 300, 115), red);
    assert_eq!(pixel(&img, 20, 822), red);
}

#[test]
fn only_matching_tagged_paths_belong_to_a_diagram_shadow() {
    let rect = "43 697 113 43 re";
    let diamond = "100 740 m 156 718 l 100 697 l 43 718 l 100 740 l h";
    for (name, mask, path, outline, moves) in [
        ("diamond", true, diamond, diamond, true),
        ("opaque", false, rect, rect, false),
        ("distinct", true, rect, "48 700 100 40 re", false),
        ("unrelated", true, "70 700 36 30 re", "70 700 36 30 re", false),
    ] {
        let file = diagram(&format!("content-shadow-{name}.pdf"), mask, path, outline);
        let doc = Opened::file(&file);
        let (key, found) = objects(&doc, 0, Grouping::Lines);
        let place = found.pictures[1].matrix.then(&Matrix::translate(0.0, 120.0));
        doc.session.place_picture(doc.ids()[0], key, 1, place);
        doc.settle();
        let red = [255, 0, 0];
        assert_eq!(color_at(&doc, 0, 310.0, 126.0), if moves { WHITE } else { red }, "{name}");
        assert_eq!(color_at(&doc, 0, 310.0, 246.0) == red, moves, "{name}");
    }
}

#[test]
fn pictures_are_added_moved_replaced_and_removed() {
    let path = sample("content-pictures.pdf");
    let doc = Opened::file(&path);
    for page in 0..2 {
        let id = doc.ids()[page];
        doc.session.add_picture(id, picture("turned.jpg"), Some(Point::new(250.0, 350.0)));
        let notices = doc.settle();
        assert!(matches!(notices[..], [Notice::PictureAdded(p)] if p == id), "{notices:?}");
        let (key, found) = objects(&doc, page, Grouping::Lines);
        let [added] = &found.pictures[..] else { panic!("page {page}: {:?}", found.pictures) };
        let bounds = added.quad().bounds();
        assert!((bounds.center().x - 250.0).abs() < 1.0 && (bounds.center().y - 350.0).abs() < 1.0);
        assert!((bounds.height() / bounds.width() - 2.0).abs() < 0.01, "it stands upright: {bounds:?}");
        let (x, y) = (250.0, 350.0);
        let (top, bottom) = (y - bounds.height() / 4.0, y + bounds.height() / 4.0);
        assert!(is_like(color_at(&doc, page, x, top), RED) && is_like(color_at(&doc, page, x, bottom), BLUE));

        // To another place and half as large.
        let move_by = Matrix { a: 0.5, b: 0.0, c: 0.0, d: 0.5, e: 0.0, f: 0.0 };
        doc.session.place_picture(id, key, 0, added.matrix.then(&move_by));
        doc.wait("moving", |s| s.undo == Some(Action::ChangePicture));
        assert_eq!(color_at(&doc, page, x, top + 40.0), WHITE);
        assert!(is_like(color_at(&doc, page, x / 2.0, top / 2.0), RED));
        // A request for the old state of the page is ignored.
        doc.session.remove_picture(id, key, 0);
        assert!(doc.settle().is_empty());

        let (key, found) = objects(&doc, page, Grouping::Lines);
        let frame = found.pictures[0].quad().bounds();
        doc.session.replace_picture(id, key, 0, picture("half.png"));
        doc.settle();
        let (key, found) = objects(&doc, page, Grouping::Lines);
        let new = found.pictures[0].quad().bounds();
        assert!((new.width() - frame.width()).abs() < 0.1 && (new.center().y - frame.center().y).abs() < 0.1);
        let (left, right) = (new.x0 + new.width() / 4.0, new.x1 - new.width() / 4.0);
        assert!(
            is_like(color_at(&doc, page, left, new.center().y), GREEN),
            "{:?}",
            color_at(&doc, page, left, new.center().y)
        );
        assert_eq!(color_at(&doc, page, right, new.center().y), WHITE, "the transparent half shows the paper");

        doc.session.remove_picture(id, key, 0);
        doc.wait("removing", |s| s.undo == Some(Action::DeletePicture));
        assert!(objects(&doc, page, Grouping::Lines).1.pictures.is_empty());
        assert_eq!(color_at(&doc, page, left, new.center().y), WHITE);
        (0..4).for_each(|_| doc.session.undo());
        doc.wait("undo", |s| s.undo.is_none());
    }
}

#[test]
fn a_removed_picture_does_not_stay_in_the_file() {
    let (path, copy) = (sample("content-remove.pdf"), temp("content-removed.pdf"));
    let doc = Opened::file(&path);
    let id = doc.ids()[0];
    let size = |path: &Path| std::fs::metadata(path).unwrap().len();
    let empty = size(&path);
    doc.session.add_picture(id, picture("turned.jpg"), None);
    doc.session.save();
    doc.wait("saving", |s| s.undo.is_some() && !s.modified);
    assert!(size(&path) > empty + 2000);
    let key = objects(&doc, 0, Grouping::Lines).0;
    doc.session.remove_picture(id, key, 0);
    doc.session.save_as(&copy);
    doc.wait("saving a copy", |s| s.path.as_deref() == Some(&copy));
    assert!(size(&copy) < empty + 500, "{} bytes, {empty} before", size(&copy));
}

/// MuPDF remembers pictures it has added; after an undo the object it remembers is gone.
#[test]
fn the_same_picture_can_be_added_again_after_undo() {
    let path = sample("content-again.pdf");
    let doc = Opened::file(&path);
    for _ in 0..2 {
        doc.session.add_picture(doc.ids()[0], picture("turned.jpg"), Some(Point::new(250.0, 350.0)));
        doc.wait("adding", |s| s.undo == Some(Action::AddPicture));
        assert!(is_like(color_at(&doc, 0, 250.0, 300.0), RED));
        doc.session.undo();
        doc.wait("undo", |s| s.undo.is_none());
    }
}

#[test]
fn webp_and_odd_png_files_are_understood() {
    let path = sample("content-formats.pdf");
    let doc = Opened::file(&path);
    for (name, expected) in [("photo.webp", RED), ("palette.png", GREEN), ("interlaced.png", BLUE)] {
        doc.session.add_picture(doc.ids()[0], picture(name), Some(Point::new(300.0, 400.0)));
        let notices = doc.settle();
        assert!(matches!(notices[..], [Notice::PictureAdded(_)]), "{name}: {notices:?}");
        let color = color_at(&doc, 0, 300.0, 400.0);
        assert!(is_like(color, expected), "{name}: {color:?}");
        doc.session.undo();
        doc.settle();
    }
    doc.session.add_picture(doc.ids()[0], PictureSource::Data(Arc::new(b"no picture".to_vec())), None);
    assert!(matches!(doc.settle()[..], [Notice::Failed(Action::AddPicture, _)]));
}
