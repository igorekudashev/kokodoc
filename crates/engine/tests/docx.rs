//! Exercise the public session API, including ZIP round trips and the tile renderer.
mod common;
use common::{Opened, temp};
use kokodoc_engine::{
    content::Align,
    images::PictureSource,
    objects::{EditChar, Grouping, LineId, PageObjects, TextEdit, TextTarget},
    pdf::{Matrix, Point},
    render::Renderer,
    search::Query,
    session::{Action, Notice, Phase, Session},
};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

fn fixture(name: &str, body: &str) -> PathBuf {
    let path = temp(name);
    let mut z = ZipWriter::new(std::fs::File::create(&path).unwrap());
    let source = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
        <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <w:body>{body}<w:sectPr><w:headerReference w:type="default" r:id="header"/>
        <w:pgSz w:w="11900" w:h="16840"/><w:pgMar w:left="1440" w:right="1440" w:top="1440" w:bottom="1440"/></w:sectPr></w:body></w:document>"#
    );
    for (name, data) in [
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="root" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        ),
        ("word/document.xml", &source),
        (
            "word/_rels/document.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="link" TargetMode="External" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/"/>
            <Relationship Id="header" Target="header.xml" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header"/>
            </Relationships>"#,
        ),
        (
            "word/styles.xml",
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Title1"><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="36"/></w:rPr></w:style></w:styles>"#,
        ),
        (
            "word/header.xml",
            r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:hdr>"#,
        ),
        ("custom/other.xml", "<leave-me-alone/>"),
    ] {
        z.start_file(name, SimpleFileOptions::default()).unwrap();
        z.write_all(data.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    path
}
const BODY: &str = r#"<w:p><w:pPr><w:pStyle w:val="Title1"/></w:pPr><w:r><w:t>Отчёт</w:t></w:r></w:p>
    <w:p><w:bookmarkStart w:id="7" w:name="test"/><w:r><w:t xml:space="preserve">Первый </w:t></w:r><w:hyperlink r:id="link"><w:r><w:rPr><w:i/></w:rPr><w:t>текст</w:t></w:r></w:hyperlink><w:bookmarkEnd w:id="7"/></w:p>
    <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cell B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Другая страница</w:t></w:r></w:p>"#;

fn part(path: &Path, name: &str) -> String {
    let mut z = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut s = String::new();
    z.by_name(name).unwrap().read_to_string(&mut s).unwrap();
    roxmltree::Document::parse(&s).unwrap();
    s
}
fn objects(o: &Opened, page: usize, grouping: Grouping) -> Arc<PageObjects> {
    let key = o.session.status().pages.entries[page].key;
    let read = || o.session.page_objects(key, grouping);
    o.wait("objects", |_| read().is_some());
    read().unwrap()
}
fn texts(o: &Opened, page: usize) -> Vec<String> {
    objects(o, page, Grouping::Paragraphs).texts.iter().map(|t| t.chars.iter().collect()).collect()
}
fn chars(s: &str) -> Vec<EditChar> {
    s.chars().map(|c| EditChar { c, keep: None, like: Some(0), face: None, size: None, color: None }).collect()
}
fn edit(o: &Opened, page: usize, index: usize, s: &str) -> TextEdit {
    let grouping = Grouping::Paragraphs;
    let shape = objects(o, page, grouping).texts[index].shape;
    let e = o.session.status().pages.entries[page];
    TextEdit { page: e.id, target: TextTarget::Existing { key: e.key, grouping, index }, chars: chars(s), shape }
}
fn saved(o: &Opened) {
    let notices = o.settle();
    assert!(matches!(&notices[..], [Notice::Saved(_)]), "{notices:?}");
    assert!(!o.session.status().modified);
}
#[test]
fn view_search_copy_style_edit_and_save_twice() {
    let path = fixture("office.DOCX", BODY);
    let o = Opened::file(&path);
    let s = &o.session;
    assert!(s.is_docx() && !s.is_diagram() && !s.is_pdf());
    assert_eq!(o.ids().len(), 2);
    assert_eq!(s.status().pages.entries[0].width, 595.);
    assert_eq!(s.status().outline[0].title, "Отчёт");
    assert_eq!(texts(&o, 0), ["Отчёт", "Первый текст", "Cell A", "Cell B"]);
    let old = o.keys();
    let objects0 = objects(&o, 0, Grouping::Paragraphs);
    assert!(objects0.texts[0].looks[0].bold);
    assert!(objects0.texts[1].looks[1].italic);
    assert!(objects0.texts[2].quad.bounds().x1 < objects0.texts[3].quad.bounds().x0);
    o.wait("details", |_| s.page_details(old[0]).is_some());
    let d = s.page_details(old[0]).unwrap();
    assert_eq!(d.links[0].uri, "https://example.org/");
    let (tx, rx) = mpsc::channel();
    s.collect_text((0, 0), (1, usize::MAX), move |text| tx.send(text).unwrap());
    let copied = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(copied.starts_with("Header\r\nОтчёт\r\nПервый текст"), "{copied}");
    assert!(copied.ends_with("Другая страница"));
    let search = s.search(Query::new("отчет").unwrap(), 1);
    o.wait("search", |_| search.is_finished());
    assert_eq!(search.hit_count(), 1);
    assert_eq!(search.locations(old[0], &d.text).len(), 1);
    assert!(o.draw(0).iter().any(|b| *b < 180));
    let mut change = edit(&o, 0, 1, "Первый текст");
    for (i, c) in change.chars.iter_mut().enumerate() {
        c.keep = Some(i);
    }
    change.chars.splice(0..6, chars("Новый & <тест>"));
    change.chars[0].color = Some([0, 154, 33]);
    change.chars[0].size = Some(18.);
    change.shape.align = Align::Center;
    s.draft_text(change.clone(), 1);
    s.draft_text(change.clone(), 2);
    assert!(o.settle().is_empty());
    let layer = s.status().pages.entries[0].layers.unwrap();
    assert_eq!(layer.original, old[0]);
    assert_eq!(s.draft().unwrap().number, 2);
    assert!(s.status().undo.is_none());
    assert!(o.draw_key(layer.above, [595, 842], 1.).as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    s.draft_text(change.clone(), 3);
    o.settle();
    assert_eq!(s.status().pages.entries[0].layers.unwrap().below, layer.below);
    s.finish_draft(false);
    o.settle();
    assert_eq!(old, o.keys());
    s.draft_text(change, 4);
    s.finish_draft(true);
    s.save();
    saved(&o);
    assert_eq!(old[1], o.keys()[1]);
    let expected = "Новый & <тест> текст";
    assert_eq!(texts(&o, 0)[1], expected);
    let first = Opened::file(&path);
    assert_eq!(texts(&first, 0)[1], expected);
    let t = &objects(&first, 0, Grouping::Paragraphs).texts[1];
    assert_eq!(t.looks[0].color, [0, 154, 33]);
    assert_eq!(t.shape.align, Align::Center);
    assert!(t.looks.last().unwrap().italic);
    let xml = part(&path, "word/document.xml");
    assert!(xml.contains("w:bookmarkStart") && xml.contains("<w:hyperlink r:id=\"link\">"));
    assert_eq!(part(&path, "custom/other.xml"), "<leave-me-alone/>");
    s.undo();
    o.settle();
    assert_eq!(o.keys(), old);
    assert!(s.status().modified);
    s.redo();
    o.settle();
    assert!(!s.status().modified);
    s.change_text(edit(&o, 0, 2, "Ячейка\nс переносом"));
    s.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&path), 0), ["Отчёт", expected, "Ячейка\nс переносом", "Cell B"]);
}

fn pixels(rgb: [u8; 3]) -> PictureSource {
    let [r, g, b] = rgb;
    PictureSource::Pixels { width: 44, height: 36, rgba: Arc::new([r, g, b, 255].repeat(44 * 36)) }
}
#[test]
fn floating_text_pictures_drag_replace_remove_and_save_as() {
    let path = fixture("docx_flow.docx", BODY);
    let o = Opened::file(&path);
    let s = &o.session;
    let mut add = edit(&o, 1, 0, "На странице\nдва");
    add.target = TextTarget::New { at: Point::new(120., 290.) };
    add.shape.wraps = false;
    let page = add.page;
    s.change_text(add);
    s.add_picture(page, pixels([240, 20, 50]), Some(Point::new(320., 330.)));
    assert!(matches!(&o.settle()[..], [Notice::PictureAdded(_)]));
    let m = Matrix::new(0., 100., 60., 0., 250., 320.);
    let key = o.keys()[1];
    s.draft_picture(page, key, 0, m, 4);
    o.settle();
    assert!(s.status().pages.entries[1].layers.is_some());
    s.finish_draft(true);
    o.settle();
    s.replace_picture(page, o.keys()[1], 0, pixels([20, 200, 40]));
    let copy = temp("docx_flow_copy.docx");
    s.save_as(&copy);
    saved(&o);
    assert_eq!(s.status().path, Some(copy.clone()));
    assert_eq!(texts(&Opened::file(&path), 1), ["Другая страница"]);
    let other = Opened::file(&copy);
    assert_eq!(texts(&other, 1), ["Другая страница", "На странице\nдва"]);
    let obj = objects(&other, 1, Grouping::Paragraphs);
    assert_eq!(obj.pictures.len(), 1);
    assert!((obj.pictures[0].matrix.e - m.e).abs() < 0.01);
    assert!(other.draw_scaled(1, 1.).as_chunks::<4>().0.contains(&[20, 200, 40, 255]));
    other.session.add_picture(other.ids()[1], pixels([0, 0, 230]), Some(Point::new(110., 110.)));
    other.settle();
    assert_eq!(objects(&other, 1, Grouping::Paragraphs).pictures[1].visible.center(), Point::new(110., 110.));
    other.session.remove_picture(other.ids()[1], other.keys()[1], 0);
    other.session.save();
    saved(&other);
    let reopened = Opened::file(&copy);
    let items = objects(&reopened, 1, Grouping::Paragraphs);
    assert_eq!(items.pictures.len(), 1);
    assert_eq!(items.pictures[0].visible.center(), Point::new(110., 110.));
    assert!(part(&copy, "word/_rels/document.xml.rels").contains("kokodoc2"));
    assert!(part(&copy, "[Content_Types].xml").contains("image/png"));
}
#[test]
fn line_target_and_multi_row_selection() {
    let path = fixture(
        "docx-lines.docx",
        "<w:p><w:r><w:t>One</w:t><w:br/><w:t>Two</w:t><w:br/><w:t>Three</w:t></w:r></w:p><w:p><w:r><w:t>Four</w:t></w:r></w:p>",
    );
    let o = Opened::file(&path);
    let grouping = Grouping::Lines;
    let rows = objects(&o, 0, grouping);
    assert_eq!(rows.texts.len(), 4);
    let page = o.ids()[0];
    let target = TextTarget::Existing { key: o.keys()[0], index: 1, grouping };
    o.session.change_text(TextEdit { page, target, chars: chars("New"), shape: rows.texts[1].shape });
    o.session.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&path), 0), ["One\nNew\nThree", "Four"]);
    let rows = objects(&o, 0, grouping);
    let (target, t) =
        rows.join_lines(o.keys()[0], &[LineId { text: 3, line: 0 }, LineId { text: 2, line: 0 }]).unwrap();
    assert_eq!(t.chars.iter().collect::<String>(), "Three Four");
    o.session.change_text(TextEdit { page, target, chars: chars("Joined"), shape: t.shape });
    o.session.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&path), 0), ["One\nNew\nJoined"]);
}

#[test]
fn restyling_preserves_highlight_and_unedited_runs() {
    let tail = r#"<w:r><w:rPr><w:lang w:val="ru-RU"/></w:rPr><w:t>часть</w:t></w:r>"#;
    let body = format!(r#"<w:p><w:r><w:rPr><w:highlight w:val="yellow"/></w:rPr><w:t>Первая </w:t></w:r>{tail}</w:p>"#);
    let path = fixture("word-highlight.docx", &body);
    let o = Opened::file(&path);
    let mut e = edit(&o, 0, 0, "Первая часть");
    for (i, c) in e.chars.iter_mut().enumerate() {
        c.keep = Some(i);
    }
    e.chars[1].size = Some(22.);
    o.session.change_text(e);
    o.session.save();
    saved(&o);
    let xml = part(&path, "word/document.xml");
    assert!(xml.contains("<w:highlight w:val='yellow'/>"));
    assert!(xml.contains(tail));
    let other = Opened::file(&path);
    let item = &objects(&other, 0, Grouping::Paragraphs).texts[0];
    assert_eq!(item.looks[item.looks_of[1]].size, 22.);
}

#[test]
fn replacing_a_wrapped_line_keeps_the_word_boundary() {
    let body = format!("<w:p><w:r><w:t>{}конец</w:t></w:r></w:p>", "слово ".repeat(40));
    let path = fixture("word-soft-wrap.docx", &body);
    let o = Opened::file(&path);
    let grouping = Grouping::Lines;
    let lines = objects(&o, 0, grouping);
    assert!(lines.texts.len() > 1);
    let rest = lines.texts[1..].iter().flat_map(|t| t.chars.iter()).collect::<String>();
    let target = TextTarget::Existing { key: o.keys()[0], index: 0, grouping };
    o.session
        .change_text(TextEdit { page: o.ids()[0], target, chars: chars("Замена"), shape: lines.texts[0].shape });
    o.session.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&path), 0), [format!("Замена {rest}")]);
}

#[test]
fn broken_packages_stale_keys_and_external_changes() {
    let path = fixture("docx-damage.docx", "<w:p>");
    let broken = Session::open(&path, &Renderer::new(|| {}), Arc::new(|| {}));
    let start = Instant::now();
    while broken.status().phase == Phase::Opening {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    assert!(matches!(broken.status().phase, Phase::Failed(_)));
    let path = fixture("docx-foreign.docx", BODY);
    let o = Opened::file(&path);
    let e = edit(&o, 0, 0, "Title");
    o.session.change_text(e.clone());
    o.session.change_text(e);
    o.settle();
    std::fs::write(&path, "external").unwrap();
    o.session.save();
    assert!(matches!(&o.settle()[..], [Notice::Failed(Action::Save, _)]));
    assert_eq!(std::fs::read(&path).unwrap(), b"external");
    let other = temp("docx-foreign-out.docx");
    o.session.save_as(&other);
    saved(&o);
    assert_eq!(texts(&Opened::file(&other), 0)[0], "Title");
    o.session.undo();
    o.settle();
    assert_eq!(texts(&o, 0)[0], "Отчёт");
}

#[test]
fn continuous_paragraph_links_large_table_and_picture_anchor() {
    let repeated = "Образец длинного текста. ".repeat(1200);
    let cell = "В таблице осталось всё. ".repeat(900);
    let body = format!(
        r#"<w:p><w:hyperlink w:anchor="destination"><w:r><w:t>Начало</w:t></w:r></w:hyperlink></w:p>
        <w:p><w:r><w:t>{repeated}</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>{cell}Конец таблицы</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        <w:p><w:bookmarkStart w:id="3" w:name="destination"/><w:r><w:t>Последний</w:t></w:r><w:bookmarkEnd w:id="3"/></w:p>"#
    );
    let path = fixture("word-flow-pages.docx", &body);
    let o = Opened::file(&path);
    let count = o.ids().len();
    assert!(count > 6);
    let key = o.keys()[0];
    o.wait("link", |_| o.session.page_details(key).is_some());
    let link = &o.session.page_details(key).unwrap().links[0];
    assert_eq!(link.target.unwrap().0, o.ids()[count - 1]);
    let search = o.session.search(Query::new("Конец таблицы").unwrap(), 0);
    o.wait("search", |_| search.is_finished());
    assert_eq!(search.hit_count(), 1);
    let page = o.ids()[2];
    o.session.add_picture(page, pixels([56, 78, 90]), Some(Point::new(77., 170.)));
    o.settle();
    assert_eq!(objects(&o, 2, Grouping::Paragraphs).pictures.len(), 1);
    o.session.save();
    saved(&o);
    let other = Opened::file(&path);
    assert_eq!(objects(&other, 2, Grouping::Paragraphs).pictures.len(), 1);
    assert_eq!(objects(&other, 1, Grouping::Paragraphs).pictures.len(), 0);
    assert_eq!(other.ids().len(), count);
    let before = texts(&other, 2)[0].clone();
    let mut e = edit(&other, 2, 0, &before.replacen("текста", "файла", 1));
    e.chars[0].size = Some(12.);
    other.session.draft_text(e, 1);
    other.session.finish_draft(true);
    other.session.save();
    saved(&other);
    let doc = part(&path, "word/document.xml");
    assert!(doc.contains("файла") && doc.contains("Конец таблицы"));
    assert_eq!(doc.matches("Образец").count(), 1200);
}

#[test]
fn page_break_in_run_and_becoming_more_than_one_page() {
    let path =
        fixture("word-break.docx", r#"<w:p><w:r><w:t>First</w:t><w:br w:type="page"/><w:t>Second</w:t></w:r></w:p>"#);
    let o = Opened::file(&path);
    assert_eq!(o.ids().len(), 2);
    assert_eq!(texts(&o, 0), ["First"]);
    assert_eq!(texts(&o, 1), ["Second"]);
    o.session.change_text(edit(&o, 1, 0, "Changed"));
    o.session.save();
    saved(&o);
    let other = Opened::file(&path);
    assert_eq!(texts(&other, 0), ["First"]);
    assert_eq!(texts(&other, 1), ["Changed"]);
    let old_keys = o.keys();
    o.session.change_text(edit(&o, 0, 0, &"wind ".repeat(4000)));
    o.settle();
    let count = o.ids().len();
    assert!(count > 2);
    assert_eq!(texts(&o, count - 1), ["Changed"]);
    o.session.undo();
    o.settle();
    assert_eq!(o.keys(), old_keys);
    o.session.redo();
    o.settle();
    assert_eq!(o.ids().len(), count);
}

use kokodoc_engine::docx::{Input, Movement, Pick, Styling};

fn go(by: Movement, forward: bool, extend: bool) -> Input {
    Input::Move { by, forward, extend }
}
fn keys(o: &Opened, inputs: impl IntoIterator<Item = Input>) {
    for input in inputs {
        o.session.word_input(input);
    }
    let n = o.settle();
    assert!(n.is_empty(), "{n:?}");
}
fn copied(o: &Opened, cut: bool) -> String {
    let (tx, rx) = mpsc::channel();
    keys(o, [Input::Copy { cut, done: Box::new(move |s| tx.send(s).unwrap()) }]);
    rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

#[test]
fn flow_enter_backspace_delete_and_plain_typing_are_real_paragraphs() {
    let path = fixture(
        "flow-structural.docx",
        r#"<w:p><w:r><w:t>Один два</w:t></w:r></w:p><w:p><w:r><w:t>Три</w:t></w:r></w:p>"#,
    );
    let o = Opened::file(&path);
    keys(&o, [go(Movement::Word, true, false), Input::Paragraph, Input::Type("Н".into()), Input::Type("овый ".into())]);
    assert_eq!(texts(&o, 0), ["Один ", "Новый два", "Три"]);
    o.session.undo();
    o.settle();
    assert_eq!(texts(&o, 0), ["Один ", "два", "Три"]);
    o.session.redo();
    o.settle();
    keys(&o, [Input::LineBreak, Input::Type("ещё ".into())]);
    o.session.save();
    saved(&o);
    let xml = part(&path, "word/document.xml");
    assert_eq!(xml.matches("<w:p>").count(), 3);
    assert_eq!(xml.matches("<w:br/>").count(), 1);
    let fresh = Opened::file(&path);
    assert_eq!(texts(&fresh, 0), ["Один ", "Новый \nещё два", "Три"]);
    keys(
        &fresh,
        [
            go(Movement::Paragraph, true, false),
            Input::Delete { word: false, forward: false },
            go(Movement::Paragraph, true, false),
            go(Movement::Character, false, false),
            Input::Delete { word: false, forward: true },
        ],
    );
    assert_eq!(texts(&fresh, 0), ["Один Новый \nещё дваТри"]);
    fresh.session.save();
    saved(&fresh);
    assert_eq!(texts(&Opened::file(&path), 0), texts(&fresh, 0));
    fresh.session.undo();
    fresh.settle();
    assert_eq!(texts(&fresh, 0), ["Один Новый \nещё два", "Три"]);
    fresh.session.redo();
    fresh.settle();
    assert!(!fresh.session.status().modified);
}

#[test]
fn flow_cursor_selection_across_pages_undo_and_save() {
    let path = fixture(
        "flow-between-pages.docx",
        r#"<w:p><w:r><w:t>Первая строка</w:t></w:r></w:p><w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Начало второй</w:t></w:r></w:p>"#,
    );
    let o = Opened::file(&path);
    let previous = o.keys();
    keys(&o, [go(Movement::Word, true, false), go(Movement::Paragraph, true, true), go(Movement::Word, true, true)]);
    assert!(!o.session.status().modified);
    let c = o.session.word_caret().unwrap();
    assert_eq!(c.page, 1);
    assert!(previous.iter().all(|&key| !o.session.word_highlights(key, &c).is_empty()));
    assert_eq!(copied(&o, false), "строка\r\nНачало ");
    keys(&o, [Input::Type("и ".into())]);
    assert_eq!(o.ids().len(), 1);
    assert_eq!(texts(&o, 0), ["Первая и второй"]);
    o.session.undo();
    o.settle();
    assert_eq!(previous, o.keys());
    assert_eq!(copied(&o, true), "строка\r\nНачало ");
    keys(&o, [Input::Paste("А\r\nБ\nВ".into()), Input::PageBreak]);
    assert_eq!(o.ids().len(), 2);
    assert_eq!(o.session.word_caret().unwrap().page, 1);
    keys(&o, [Input::SelectAll]);
    assert_eq!(copied(&o, false), "Первая А\r\nБ\r\nВ\r\nвторой");
    o.session.save();
    saved(&o);
    let fresh = Opened::file(&path);
    assert_eq!(texts(&fresh, 0), ["Первая А", "Б", "В"]);
    assert_eq!(texts(&fresh, 1), ["второй"]);
    keys(&fresh, [go(Movement::Document, true, false), go(Movement::Line, false, false)]);
    assert_eq!(fresh.session.word_caret().unwrap().page, 0);
}

#[test]
fn flow_works_in_empty_paragraphs_and_keeps_links_and_styles() {
    let path = fixture(
        "flow-blank.docx",
        r#"<w:p/><w:p><w:bookmarkStart w:id="7" w:name="x"/><w:hyperlink r:id="link"><w:r><w:rPr><w:i/></w:rPr><w:t>один два</w:t></w:r></w:hyperlink><w:bookmarkEnd w:id="7"/></w:p>"#,
    );
    let o = Opened::file(&path);
    keys(
        &o,
        [
            Input::Format(Styling::ToggleBold),
            Input::Type("Привет".into()),
            go(Movement::Paragraph, true, false),
            go(Movement::Word, true, false),
            Input::Paragraph,
            Input::Format(Styling::Align(Align::Right)),
            go(Movement::Document, true, true),
            Input::Format(Styling::Color([210, 40, 52])),
        ],
    );
    o.session.save();
    saved(&o);
    let fresh = Opened::file(&path);
    assert_eq!(texts(&fresh, 0), ["Привет", "один ", "два"]);
    let ts = &objects(&fresh, 0, Grouping::Paragraphs).texts;
    assert!(ts[0].looks[0].bold);
    assert!(ts[1].looks[0].italic && ts[2].looks[0].italic);
    assert_eq!(ts[2].looks[0].color, [210, 40, 52]);
    assert_eq!(ts[2].shape.align, Align::Right);
    let xml = part(&path, "word/document.xml");
    assert_eq!(xml.matches("<w:hyperlink ").count(), 2);
    assert_eq!(xml.matches("<w:bookmarkStart").count(), 1);
    assert_eq!(xml.matches("<w:bookmarkEnd").count(), 1);
}

#[test]
fn flow_table_edit_does_not_merge_cells_or_destroy_media() {
    let path = fixture("flow-table.docx", BODY);
    let o = Opened::file(&path);
    let t = &objects(&o, 0, Grouping::Paragraphs).texts[2];
    let at = t.lines[0].origin;
    keys(
        &o,
        [
            Input::Point(o.ids()[0], at, Pick::Place),
            go(Movement::LineEdge, true, false),
            Input::Paragraph,
            Input::Type("Строка".into()),
            go(Movement::Cell, true, false),
            Input::Delete { forward: false, word: false },
            Input::Type("B: ".into()),
        ],
    );
    assert_eq!(texts(&o, 0), ["Отчёт", "Первый текст", "Cell A", "Строка", "B: Cell B"]);
    o.session.add_picture(o.ids()[0], pixels([120, 3, 200]), Some(Point::new(402., 230.)));
    o.settle();
    keys(&o, [Input::SelectAll, Input::Paste("Новые\nабзацы".into())]);
    o.session.save();
    saved(&o);
    let fresh = Opened::file(&path);
    assert_eq!(texts(&fresh, 0), ["Новые", "абзацы"]);
    assert_eq!(objects(&fresh, 0, Grouping::Paragraphs).pictures.len(), 1);
    assert_eq!(part(&path, "word/document.xml").matches("<w:tc>").count(), 2);
}

#[test]
fn flow_wraps_while_typing_and_keeps_unaffected_pages() {
    let path = fixture("flow-typing.docx", BODY);
    let o = Opened::file(&path);
    let old = o.keys();
    keys(&o, [go(Movement::Paragraph, true, false), Input::Type("П".into()), Input::Type("о".into())]);
    assert_eq!(o.keys()[1], old[1]);
    let c = o.session.word_caret().unwrap();
    keys(&o, [Input::Type("текст ".repeat(6000))]);
    assert!(o.ids().len() > 3);
    assert!(o.session.word_caret().unwrap().page > c.page);
    keys(&o, [go(Movement::Document, false, false), Input::SelectAll]);
    assert!(copied(&o, false).contains("По"));
    o.session.undo();
    o.settle();
    assert_eq!(o.keys(), old);
    assert!(!o.session.status().modified);
    o.session.redo();
    o.settle();
    assert!(o.ids().len() > 3);
}

#[test]
fn flow_uses_the_following_style_and_opens_an_empty_body() {
    let path = fixture(
        "flow-title.docx",
        r#"<w:p><w:pPr><w:pStyle w:val="Title1"/></w:pPr><w:r><w:t>Заголовок</w:t></w:r></w:p>"#,
    );
    let o = Opened::file(&path);
    keys(&o, [go(Movement::Document, true, false), Input::Paragraph, Input::Type("Текст".into())]);
    assert_eq!(o.session.status().outline.len(), 1);
    o.session.save();
    saved(&o);
    let fresh = Opened::file(&path);
    assert_eq!(fresh.session.status().outline.len(), 1);
    let t = &objects(&fresh, 0, Grouping::Paragraphs).texts;
    assert_eq!(t[0].looks[0].size, 18.);
    assert!(t[0].looks[0].bold && !t[1].looks[0].bold);
    assert!(t[1].looks[0].size < 18.);

    let blank = fixture("flow-empty-body.docx", "");
    let o = Opened::file(&blank);
    keys(&o, [Input::Type("Начало".into()), Input::Paragraph, Input::Type("Конец".into())]);
    o.session.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&blank), 0), ["Начало", "Конец"]);
}

#[test]
fn flow_join_keeps_inherited_style_and_floating_label() {
    let path = fixture(
        "flow-joined-title.docx",
        r#"<w:p><w:pPr><w:pStyle w:val="Title1"/></w:pPr><w:r><w:t>Начало</w:t></w:r></w:p>
        <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>текст</w:t></w:r></w:p>"#,
    );
    let o = Opened::file(&path);
    let mut add = edit(&o, 1, 0, "Надпись");
    add.target = TextTarget::New { at: Point::new(120., 290.) };
    add.shape.wraps = false;
    o.session.change_text(add);
    keys(&o, [go(Movement::Paragraph, true, false), Input::Delete { forward: false, word: false }]);
    assert_eq!(texts(&o, 0), ["Началотекст", "Надпись"]);
    o.session.save();
    saved(&o);
    let fresh = Opened::file(&path);
    assert_eq!(texts(&fresh, 0), texts(&o, 0));
    let t = &objects(&fresh, 0, Grouping::Paragraphs).texts[0];
    assert!(t.looks[t.looks_of[0]].bold);
    assert!(!t.looks[t.looks_of[6]].bold);
    keys(&fresh, [Input::SelectAll]);
    assert_eq!(copied(&fresh, false), "Началотекст");
}

#[test]
fn flow_repeated_splits_and_joins_preserve_text_after_saving() {
    let path = fixture(
        "flow-repeated.docx",
        &r#"<w:p/><w:p><w:r><w:t>Раз два</w:t></w:r><w:r><w:t> три</w:t></w:r></w:p>"#.repeat(4),
    );
    let o = Opened::file(&path);
    let mut random = 53u32;
    for pass in 0..8 {
        let inputs = (0..35).map(|_| {
            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
            let forward = random & 0x40 != 0;
            let extend = random & 0x300 == 0;
            match random >> 28 {
                0..=2 => go(Movement::Character, forward, extend),
                3..=4 => go(Movement::Word, forward, extend),
                5 => go(Movement::Document, forward, false),
                6..=7 => go(Movement::Paragraph, forward, extend),
                8..=10 => Input::Delete { forward, word: random & 0x800 != 0 },
                11..=12 => Input::Paragraph,
                13 => Input::Paste("А\r\nБ".into()),
                _ => Input::Type("ж".into()),
            }
        });
        keys(&o, inputs);
        o.session.undo();
        o.session.redo();
        keys(&o, [Input::Type("!".into()), Input::SelectAll]);
        let expected = copied(&o, false);
        o.session.save();
        saved(&o);
        let fresh = Opened::file(&path);
        keys(&fresh, [Input::SelectAll]);
        assert_eq!(copied(&fresh, false), expected, "iteration {pass}");
        keys(&o, [go(Movement::Document, false, false)]);
    }
}

#[test]
#[ignore = "large synthetic Word book"]
fn large_book() {
    let mut body = String::new();
    for page in 0..10_000 {
        body.push_str("<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Section ");
        body.push_str(&page.to_string());
        body.push_str("</w:t></w:r></w:p>");
        for _ in 0..10 {
            body.push_str("<w:p><w:r><w:t>В этой главе проверяется скорость вёрстки длинного документа. Первый абзац с текстом и пробелами. Ещё одна строка для переноса слов на следующую строку.</w:t></w:r></w:p>");
        }
    }
    let path = fixture("kokodoc-large.docx", &body);
    drop(body);
    let start = Instant::now();
    let o = Opened::file(&path);
    let opened = start.elapsed();
    assert_eq!(o.ids().len(), 10_000);
    let draw = Instant::now();
    assert!(o.draw(9876).iter().any(|c| *c < 220));
    let drawn = draw.elapsed();
    let e = edit(&o, 9876, 1, "Новая строка");
    let start = Instant::now();
    for i in 1..=25 {
        o.session.draft_text(e.clone(), i);
        o.settle();
        assert_eq!(o.session.draft().unwrap().number, i);
    }
    let draft = start.elapsed() / 25;
    let start = Instant::now();
    o.session.finish_draft(true);
    o.settle();
    let commit = start.elapsed();
    let start = Instant::now();
    let q = o.session.search(Query::new("Новая строка").unwrap(), 9876);
    o.wait("search", |_| q.is_finished());
    assert_eq!(q.hit_count(), 1);
    let search = start.elapsed();
    let start = Instant::now();
    let copy = temp("kokodoc-large-copy.docx");
    o.session.save_as(&copy);
    saved(&o);
    let save = start.elapsed();
    eprintln!(
        "10 000 pages: open {opened:?}, render {drawn:?}, draft {draft:?}, commit {commit:?}, search {search:?}, save {save:?}"
    );
    assert_eq!(texts(&Opened::file(&copy), 9876)[1], "Новая строка");
    let at = objects(&o, 9876, Grouping::Paragraphs).texts[1].lines[0].origin;
    keys(&o, [Input::Point(o.ids()[9876], at, Pick::Place)]);
    let before = o.keys();
    let start = Instant::now();
    for _ in 0..25 {
        keys(&o, [Input::Type("я".into())]);
    }
    let key = start.elapsed() / 25;
    assert_eq!(before[0], o.keys()[0]);
    assert!(texts(&o, 9876)[1].starts_with(&"я".repeat(25)));
    keys(&o, [go(Movement::LineEdge, true, false)]);
    let start = Instant::now();
    keys(&o, [Input::Paragraph]);
    let split = start.elapsed();
    assert_eq!(before[0], o.keys()[0]);
    assert_eq!(o.ids().len(), 10_000);
    o.session.undo();
    o.session.redo();
    keys(&o, [Input::Type("Ещё абзац".into())]);
    o.session.save();
    saved(&o);
    assert_eq!(texts(&Opened::file(&copy), 9876)[2], "Ещё абзац");
    eprintln!("10 000 pages: typing {key:?} per keystroke, new paragraph {split:?}");
}
