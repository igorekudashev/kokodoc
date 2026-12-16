mod common;
use common::{Opened, temp};
use kokodoc_engine::{
    pdf::{Point, Rect},
    search::Query,
    session::{Notice, Phase},
    vsdx::{Change, Kind, Scene},
};
use std::{
    io::{Read, Write},
    sync::Arc,
    time::Instant,
};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

fn fixture(name: &str) -> std::path::PathBuf {
    fixture_with_page(name, "<PageContents><Shapes/></PageContents>")
}

fn fixture_with_page(name: &str, second: &str) -> std::path::PathBuf {
    let path = temp(name);
    let mut z = ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, data) in [
        ("[Content_Types].xml", "<Types xmlns='http://schemas.openxmlformats.org/package/2006/content-types'/>"),
        ("visio/document.xml", "<VisioDocument/>"),
        (
            "visio/pages/pages.xml",
            "<Pages xmlns:r='urn:r'><Page Name='Test'><PageSheet><Cell N='PageWidth' V='10'/><Cell N='PageHeight' V='8'/></PageSheet><Rel r:id='a'/></Page><Page><PageSheet/><Rel r:id='b'/></Page></Pages>",
        ),
        (
            "visio/pages/_rels/pages.xml.rels",
            "<Relationships><Relationship Id='a' Target='page7.xml'/><Relationship Id='b' Target='page1.xml'/></Relationships>",
        ),
        ("visio/pages/page1.xml", second),
        (
            "visio/pages/page7.xml",
            "<PageContents><Shapes><Shape ID='1' Type='Shape'><Cell N='PinX' V='2'/><Cell N='PinY' V='4'/><Cell N='Width' V='2'/><Cell N='Height' V='1'/><Cell N='FillForegnd' V='#008800'/><Section N='Character'><Row IX='0'><Cell N='Size' V='0.14'/></Row><Row IX='1'><Cell N='Style' V='1'/></Row></Section><Section N='Geometry' IX='0'><Row T='RelMoveTo' IX='1'/><Row T='RelLineTo' IX='2'><Cell N='X' V='1'/></Row><Row T='RelLineTo' IX='3'><Cell N='X' V='1'/><Cell N='Y' V='1'/></Row><Row T='RelLineTo' IX='4'><Cell N='Y' V='1'/></Row></Section><Text><cp IX='0'/>Исходный <cp IX='1'/>текст\n</Text></Shape></Shapes></PageContents>",
        ),
        ("custom/opaque.dat", "untouched"),
    ] {
        z.start_file(name, SimpleFileOptions::default()).unwrap();
        z.write_all(data.as_bytes()).unwrap();
    }
    z.finish().unwrap();
    path
}
fn scene(o: &Opened) -> Arc<Scene> {
    o.session.diagram(o.keys()[0]).unwrap()
}
fn read(path: &std::path::Path, name: &str) -> String {
    let mut z = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut data = String::new();
    z.by_name(name).unwrap().read_to_string(&mut data).unwrap();
    data
}

#[test]
fn edit_render_search_and_save_twice() {
    let path = fixture("shapes.VSDX");
    let o = Opened::file(&path);
    assert_eq!(o.ids().len(), 2);
    let page = o.ids()[0];
    let session = &o.session;
    assert!(session.is_diagram());
    assert_eq!(scene(&o).shape(1).unwrap().text(), "Исходный текст");
    assert_eq!(scene(&o).hit(Point::new(145., 290.), 2.).unwrap().id, 1);
    let pixels = o.draw_scaled(0, 1.);
    assert!(pixels.as_chunks::<4>().0.contains(&[0, 136, 0, 255]));
    let change = |c| session.change_diagram(page, c);
    change(Change::Label { id: 1, text: "Тест & <правка>\nЛиния".into() });
    change(Change::Add { kind: Kind::Decision, at: Point::new(360., 288.), text: "Решение".into() });
    change(Change::Connect {
        start: Point::new(216., 288.),
        end: Point::new(297., 288.),
        targets: [Some(1), Some(2)],
        arrow: true,
    });
    change(Change::Move { id: 1, delta: Point::new(12., -5.) });
    assert!(o.settle().is_empty());
    assert_eq!(scene(&o).shape(3).unwrap().route[0], Point::new(228., 283.));
    session.undo();
    o.settle();
    assert_eq!(scene(&o).shape(3).unwrap().route[0], Point::new(216., 288.));
    session.redo();
    session.save();
    assert!(matches!(&o.settle()[..], [Notice::Saved(_)]));
    assert!(!session.status().modified);
    let search = session.search(Query::new("правка").unwrap(), 0);
    o.wait("search", |_| search.is_finished());
    assert_eq!(search.hit_count(), 1);
    change(Change::Resize { id: 2, frame: Rect::new(300., 247., 420., 330.) });
    session.save();
    let notices = o.settle();
    assert!(matches!(&notices[..], [Notice::Saved(_)]), "{notices:?}");
    let other = Opened::file(&path);
    let s = scene(&other);
    assert_eq!(s.shape(3).unwrap().ends, [Some(1), Some(2)]);
    let end = s.shape(3).unwrap().route[1];
    assert!((end.x - 300.).abs() < 0.001 && (end.y - 288.5).abs() < 0.001, "{end:?}");
    assert_eq!(s.shape(1).unwrap().text(), "Тест & <правка>\nЛиния");
    assert_eq!(s.shape(2).unwrap().frame(), Rect::new(300., 247., 420., 330.));
    assert_eq!(read(&path, "custom/opaque.dat"), "untouched");
    assert_eq!(read(&path, "visio/pages/page1.xml"), "<PageContents><Shapes/></PageContents>");
    change(Change::Delete(2));
    session.save_as(&temp("delete.vsdx"));
    o.settle();
    let deleted = Opened::file(&temp("delete.vsdx"));
    assert_eq!(scene(&deleted).shapes.len(), 1);
    deleted.renderer.shutdown();
    assert!(!read(&temp("delete.vsdx"), "visio/pages/page7.xml").contains("FromSheet="));
    session.undo();
    o.settle();
    assert!(session.status().modified);
    o.renderer.shutdown();
    other.renderer.shutdown();
}
#[test]
fn labels_keep_adjacent_runs_and_pictures_survive_round_trip() {
    let path = fixture("rich.vsdx");
    let o = Opened::file(&path);
    let [first, second] = o.ids()[..] else { panic!() };
    let rich = "Изменённый & другой текст";
    let at = Point::new(204., 202.);
    o.session.change_diagram(first, Change::Label { id: 1, text: rich.into() });
    o.session.change_diagram(first, Change::Align { id: 1, align: 0 });
    o.session.change_diagram(second, Change::Add { kind: Kind::Ellipse, at, text: "Овал".into() });
    o.session.change_diagram(second, Change::Paint { id: 2, fill: true, color: 0xffaabbcc });
    o.session.change_diagram(second, Change::Align { id: 2, align: 2 });
    let source = kokodoc_engine::images::PictureSource::Pixels {
        width: 20,
        height: 30,
        rgba: Arc::new([2, 4, 8, 255].repeat(600)),
    };
    o.session.add_picture(second, source, Some(Point::new(50., 50.)));
    o.session.change_diagram(second, Change::Rotate { id: 3 });
    o.session.save();
    let notices = o.settle();
    assert!(matches!(&notices[..], [Notice::Saved(_)]), "{notices:?}");
    let other = Opened::file(&path);
    let body = read(&path, "visio/pages/page7.xml");
    assert!(body.contains("<cp IX='1'/>текст"));
    assert_eq!(scene(&other).shape(1).unwrap().text(), rich);
    assert_eq!(scene(&other).shape(1).unwrap().alignment(), 0);
    let s = other.session.diagram(other.keys()[1]).unwrap();
    assert_eq!(s.shape(2).unwrap().fill, 0xffaabbcc);
    assert_eq!(s.shape(2).unwrap().text(), "Овал");
    assert_eq!(s.shape(2).unwrap().alignment(), 2);
    assert!(s.shape(3).unwrap().picture());
    assert!(other.draw_scaled(1, 1.).as_chunks::<4>().0.contains(&[2, 4, 8, 255]));
    assert_eq!(other.draw_scaled(1, 1.), o.draw_scaled(1, 1.));
    o.renderer.shutdown();
    other.renderer.shutdown();
}

#[test]
fn inline_typing_reuses_the_background_and_commits_as_one_step() {
    let path = fixture("inline.vsdx");
    let o = Opened::file(&path);
    let doc = &o.session;
    let page = o.ids()[0];
    let original = o.keys()[0];
    let preview = |version, text: &str| {
        doc.preview_label(page, 1, text.into(), version);
        assert!(o.settle().is_empty());
        let status = doc.status();
        assert_eq!(status.pages.entries[0].key, original);
        assert!(!status.modified && status.undo.is_none());
        let draft = doc.draft().unwrap();
        assert_eq!(draft.number, version);
        (status.pages.entries[0].layers.unwrap(), draft)
    };
    let (a, draft) = preview(1, "Тест\n\nЖ\n");
    assert_eq!(draft.lines.len(), 4);
    assert_eq!(draft.lines[0].chars, 0..5);
    assert_eq!(draft.lines[1].chars, 5..6);
    assert_eq!(draft.lines[2].chars, 6..8);
    assert_eq!(draft.lines[3].chars, 8..8);
    assert!(draft.lines.windows(2).all(|pair| pair[0].origin.y < pair[1].origin.y));
    let bg = o.draw_key(a.below, [720, 576], 1.);
    let (empty, blank) = preview(2, "");
    assert_eq!(empty.below, a.below);
    assert_eq!(blank.lines.len(), 1);
    assert_eq!(blank.lines[0].edges, [0.]);
    assert!(o.draw_key(empty.above, [720, 576], 1.).iter().all(|&b| b == 0));
    doc.finish_draft(false);
    assert!(o.settle().is_empty());
    assert!(doc.draft().is_none() && doc.status().pages.entries[0].layers.is_none());
    assert_eq!(scene(&o).shape(1).unwrap().text(), "Исходный текст");
    let (first, _) = preview(3, "Начало");
    let text = "Проверка автоматического переноса слов и точного курсора";
    for i in 4..70 {
        doc.preview_label(page, 1, format!("Быстрый набор {i}"), i);
    }
    let (last, draft) = preview(70, text);
    assert_eq!(first.below, last.below);
    assert_ne!(first.above, last.above);
    assert!(draft.lines.len() > 1);
    assert_eq!(draft.lines.last().unwrap().chars.end, text.chars().count());
    let fg = o.draw_key(last.above, [720, 576], 1.);
    assert!(fg.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    doc.change_diagram(page, Change::Label { id: 1, text: text.into() });
    assert!(o.settle().is_empty());
    assert!(doc.draft().is_none() && doc.status().pages.entries[0].layers.is_none());
    let drawn = o.draw_scaled(0, 1.);
    assert_ne!(drawn, bg);
    // A separate premultiplied glyph layer rounds the coverage to eight bits before
    // compositing. Outside the label there must be no changes at all.
    let pixels = fg.as_chunks::<4>().0.iter().zip(bg.as_chunks::<4>().0).zip(drawn.as_chunks::<4>().0);
    for (i, ((front, back), pixel)) in pixels.enumerate() {
        let p = Point::new((i % 720) as f32, (i / 720) as f32);
        if !last.area.contains(p) {
            assert_eq!(pixel, back);
        } else {
            for c in 0..3 {
                let mixed = front[c] as u16 + (back[c] as u16 * (255 - front[3] as u16) + 127) / 255;
                assert!(mixed.abs_diff(pixel[c] as u16) <= 2, "{p:?}: {front:?} {back:?} {pixel:?}");
            }
        }
    }
    let shape = scene(&o).get(1).unwrap();
    let glyphs = &shape.text_layout().chars;
    for line in &draft.lines {
        for (i, c) in glyphs[line.chars.clone()].iter().enumerate() {
            let at = line.at(line.edges[i], line.ascent);
            assert!((at.x - c.quad.ul.x).abs() < 0.001 && (at.y - c.quad.ul.y).abs() < 0.001);
        }
    }
    doc.undo();
    assert!(o.settle().is_empty());
    assert!(!doc.status().modified && doc.status().undo.is_none());
    assert_eq!(o.keys()[0], original);
    o.renderer.shutdown();
}

#[test]
fn rotated_label_caret_tracks_the_saved_glyphs() {
    let path = fixture("rotated-label.vsdx");
    let o = Opened::file(&path);
    let page = o.ids()[0];
    let text = "Поворот";
    o.session.change_diagram(page, Change::Rotate { id: 1 });
    o.session.preview_label(page, 1, text.into(), 1);
    assert!(o.settle().is_empty());
    let draft = o.session.draft().unwrap();
    assert!(draft.lines[0].dir.y.abs() > 0.999);
    o.session.change_diagram(page, Change::Label { id: 1, text: text.into() });
    o.session.save();
    assert!(matches!(o.settle().as_slice(), [Notice::Saved(_)]));
    let reopened = Opened::file(&path);
    let shape = scene(&reopened).get(1).unwrap();
    let line = &draft.lines[0];
    let corner = line.at(*line.edges.last().unwrap(), line.descent);
    let last = shape.text_layout().chars.last().unwrap().quad.lr;
    assert!((corner.x - last.x).abs() < 0.001 && (corner.y - last.y).abs() < 0.001);
    reopened.renderer.shutdown();
    o.renderer.shutdown();
}

#[test]
fn nested_labels_and_connections_follow_a_group() {
    let path = fixture_with_page(
        "group.vsdx",
        "<PageContents><Shapes>
        <Shape Type='Group' ID='20'><Cell N='PinX' V='3'/><Cell N='PinY' V='3'/>
        <Cell N='Width' V='2'/><Cell N='Height' V='1'/><Shapes>
        <Shape Type='Shape' ID='21'><Cell N='Width' V='2'/><Cell N='Height' V='1'/>
        <Text>Вложенный</Text></Shape></Shapes></Shape>
        <Shape ID='22'><Cell N='BeginX' V='4'/><Cell N='BeginY' V='3'/>
        <Cell N='EndX' V='6'/><Cell N='EndY' V='3'/></Shape></Shapes>
        <Connects><Connect FromSheet='22' FromCell='BeginX' ToSheet='21'/></Connects>
        </PageContents>",
    );
    let o = Opened::file(&path);
    let s = o.session.diagram(o.keys()[1]).unwrap();
    let center = s.shape(21).unwrap().text_bounds().center();
    assert_eq!(s.hit(center, 1.).unwrap().id, 20);
    assert_eq!(s.label_at(20, center).unwrap().id, 21);
    assert_eq!(s.connections(20).next().unwrap().id, 22);
    let page = o.ids()[1];
    o.session.change_diagram(page, Change::Label { id: 21, text: "Дочерний".into() });
    o.session.change_diagram(page, Change::Move { id: 20, delta: Point::new(8., 2.) });
    o.session.save();
    assert!(matches!(o.settle().as_slice(), [Notice::Saved(_)]));
    let other = Opened::file(&path);
    let t = other.session.diagram(other.keys()[1]).unwrap();
    assert_eq!(t.shape(21).unwrap().text(), "Дочерний");
    assert_eq!(t.shape(22).unwrap().route[0], Point::new(296., 578.));
    assert_eq!(t.shape(22).unwrap().ends[0], Some(21));
    assert_eq!(other.draw_scaled(1, 1.), o.draw_scaled(1, 1.));
    other.renderer.shutdown();
    o.session.change_diagram(page, Change::Delete(20));
    o.session.save();
    assert!(matches!(o.settle().as_slice(), [Notice::Saved(_)]));
    let after = Opened::file(&path);
    assert!(after.session.diagram(after.keys()[1]).unwrap().shapes.is_empty());
    assert!(!read(&path, "visio/pages/page1.xml").contains("FromSheet="));
    after.renderer.shutdown();
    o.renderer.shutdown();
}

#[test]
fn refuses_external_overwrite_and_keeps_unsaved_changes() {
    let path = fixture("external.vsdx");
    let o = Opened::file(&path);
    o.session.change_diagram(o.ids()[0], Change::Move { id: 1, delta: Point::new(10., 10.) });
    std::fs::write(&path, "external changes").unwrap();
    o.session.save();
    assert!(matches!(o.settle().as_slice(), [Notice::Failed(..)]));
    assert!(o.session.status().modified);
    assert_eq!(std::fs::read(&path).unwrap(), b"external changes");
    let copy = temp("rescued.vsdx");
    o.session.save_as(&copy);
    assert!(matches!(o.settle().as_slice(), [Notice::Saved(_)]));
    let rescued = Opened::file(&copy);
    assert_eq!(scene(&rescued).shape(1).unwrap().frame().center(), Point::new(154., 298.));
    rescued.renderer.shutdown();
    o.renderer.shutdown();
}

#[test]
fn malformed_package_is_refused() {
    let path = temp("broken.vsdx");
    std::fs::write(&path, "broken").unwrap();
    let r = kokodoc_engine::render::Renderer::new(|| {});
    let o = Opened { session: kokodoc_engine::session::Session::open(&path, &r, Arc::new(|| {})), renderer: r };
    o.wait("failure", |s| matches!(s.phase, Phase::Failed(_)));
    o.renderer.shutdown();
}

#[test]
#[ignore = "requires a local Visio sample in testdata/generated/visio"]
fn large_diagram() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/generated/visio/large.vsdx");
    let start = Instant::now();
    let o = Opened::file(&path);
    let page = o.ids()[0];
    let s = scene(&o);
    let details = o.session.page_details(o.keys()[0]).unwrap();
    println!(
        "open {:?}, {} shapes, {} chars, {} lines",
        start.elapsed(),
        s.shapes.len(),
        details.text.chars.len(),
        details.text.lines.len()
    );
    let start = Instant::now();
    let pixels = o.draw_scaled(0, 0.045);
    println!(
        "overview {:?}, {} nonwhite pixels",
        start.elapsed(),
        pixels.as_chunks::<4>().0.iter().filter(|p| p[0] < 254).count()
    );
    assert!(s.shapes.len() > 1000 && details.text.chars.len() > 50000);
    let shape = s.shapes.iter().find(|s| !s.is_line() && !s.text().is_empty() && !s.group).unwrap();
    let start = Instant::now();
    let id = shape.id;
    o.session.change_diagram(page, Change::Move { id, delta: Point::new(5., 6.) });
    o.session.change_diagram(page, Change::Label { id, text: "Проверка <A> & Б".into() });
    assert!(o.settle().is_empty());
    println!("move + label {:?}", start.elapsed());
    let start = Instant::now();
    let copy = temp("large-edited.vsdx");
    o.session.save_as(&copy);
    let notices = o.settle();
    assert!(matches!(&notices[..], [Notice::Saved(_)]), "{notices:?}");
    println!("save {:?}", start.elapsed());
    let second = Opened::file(&copy);
    assert_eq!(scene(&second).shapes.len(), s.shapes.len());
    assert_eq!(scene(&second).shape(id).unwrap().text(), "Проверка <A> & Б");
    assert_eq!(scene(&second).shape(id).unwrap().frame(), scene(&o).shape(id).unwrap().frame());
    o.renderer.shutdown();
    second.renderer.shutdown();
}
