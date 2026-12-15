//! Filling in forms.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{Opened, build, dict, numbers, save, temp};
use kokodoc_engine::forms::{Field, FieldKind, FieldValue};
use kokodoc_engine::pdf::{Document, Obj};
use kokodoc_engine::session::{Action, PageDetails};

/// Adds a box for a field to a page and returns it.
fn widget<'d>(doc: &'d Document, page: usize, rect: [f32; 4], more: &[(&str, Obj<'d>)]) -> Obj<'d> {
    let page = doc.page_object(page).unwrap();
    let basics = [
        ("Type", doc.new_name("Annot").unwrap()),
        ("Subtype", doc.new_name("Widget").unwrap()),
        ("Rect", numbers(doc, &rect)),
        ("F", doc.new_int(4).unwrap()),
        ("P", page.clone()),
    ];
    let widget = doc.add_object(&dict(doc, &basics)).unwrap();
    more.iter().for_each(|(key, value)| widget.set(key, value).unwrap());
    if page.get("Annots").is_none() {
        page.set("Annots", &doc.new_array().unwrap()).unwrap();
    }
    page.get("Annots").unwrap().push(&widget).unwrap();
    widget
}

fn list<'d>(doc: &'d Document, items: &[Obj<'d>]) -> Obj<'d> {
    let array = doc.new_array().unwrap();
    items.iter().for_each(|i| array.push(i).unwrap());
    array
}

/// Two states of a button; the names say nothing about its look.
fn states<'d>(doc: &'d Document, on: &str) -> Obj<'d> {
    let look = |content: &str| {
        let form = [("Subtype", doc.new_name("Form").unwrap()), ("BBox", numbers(doc, &[0.0, 0.0, 14.0, 14.0]))];
        doc.add_stream(content.as_bytes(), Some(&dict(doc, &form)), false).unwrap()
    };
    let both = [(on, look("0 g 2 2 10 10 re f")), ("Off", look("0 G 1 1 12 12 re S"))];
    dict(doc, &[("N", dict(doc, &both))])
}

/// A form with fields of all kinds. The name is shown on both pages.
fn sample(name: &str) -> PathBuf {
    let path = temp(name);
    let doc = build(&[([400.0, 600.0], String::new()), ([400.0, 600.0], String::new())]);
    let doc = &doc;
    let (text, name) = (|t: &str| doc.new_text(t).unwrap(), |n: &str| doc.new_name(n).unwrap());
    let number = |n: i64| doc.new_int(n).unwrap();
    let look = || ("DA", doc.new_string(b"/Helv 0 Tf 0 0 1 rg").unwrap());

    let person = doc.add_object(&dict(doc, &[("FT", name("Tx")), ("T", text("person")), look()])).unwrap();
    let boxes: Vec<Obj> =
        (0..2).map(|page| widget(doc, page, [50.0, 540.0, 250.0, 560.0], &[("Parent", person.clone())])).collect();
    person.set("Kids", &list(doc, &boxes)).unwrap();
    let border = dict(doc, &[("BC", numbers(doc, &[1.0, 0.0, 0.0])), ("BG", numbers(doc, &[0.9]))]);
    let notes = [("FT", name("Tx")), ("T", text("notes")), ("Ff", number(1 << 12)), ("MK", border), look()];
    let code = [("FT", name("Tx")), ("T", text("code")), ("Ff", number(1 << 24)), ("MaxLen", number(6)), look()];
    let agree = [("FT", name("Btn")), ("T", text("agree")), ("AS", name("Off")), ("AP", states(doc, "Ja"))];
    let pair = |a: &str, b: &str| list(doc, &[text(a), text(b)]);
    let cities = list(doc, &[pair("msk", "Москва"), pair("spb", "Санкт-Петербург")]);
    let city = [("FT", name("Ch")), ("T", text("city")), ("Ff", number(1 << 17)), ("Opt", cities), look()];
    let days = list(doc, &["Mo", "Di", "Mi"].map(text));
    let days = [("FT", name("Ch")), ("T", text("days")), ("Ff", number(1 << 21)), ("Opt", days), look()];
    let locked = [("FT", name("Tx")), ("T", text("locked")), ("Ff", number(1)), ("V", text("fixed")), look()];
    let mut fields = vec![
        person,
        widget(doc, 0, [50.0, 440.0, 250.0, 520.0], &notes),
        widget(doc, 0, [50.0, 400.0, 170.0, 420.0], &code),
        widget(doc, 0, [50.0, 370.0, 64.0, 384.0], &agree),
        widget(doc, 0, [50.0, 340.0, 200.0, 360.0], &city),
        widget(doc, 0, [50.0, 270.0, 200.0, 330.0], &days),
        widget(doc, 0, [50.0, 240.0, 200.0, 260.0], &locked),
    ];
    let group = doc.add_object(&dict(doc, &[("FT", name("Btn")), ("T", text("size"))])).unwrap();
    group.set("Ff", &number((1 << 15) | (1 << 14))).unwrap();
    let buttons: Vec<Obj> = ["S", "M"]
        .iter()
        .zip([80.0, 110.0])
        .map(|(state, x)| {
            let more = [("Parent", group.clone()), ("AS", name("Off")), ("AP", states(doc, state))];
            widget(doc, 0, [x, 370.0, x + 14.0, 384.0], &more)
        })
        .collect();
    group.set("Kids", &list(doc, &buttons)).unwrap();
    fields.push(group);
    let form = dict(doc, &[("Fields", list(doc, &fields)), ("XFA", doc.new_string(b"<xfa/>").unwrap())]);
    doc.trailer().unwrap().get("Root").unwrap().set("AcroForm", &form).unwrap();
    save(doc, &path, None);
    path
}

fn details(doc: &Opened, page: usize) -> Arc<PageDetails> {
    let key = doc.session.status().pages.entries[page].key;
    doc.wait("details of the page", |_| doc.session.page_details(key).is_some());
    doc.session.page_details(key).unwrap()
}

fn values(fields: &[Field]) -> Vec<&str> {
    fields.iter().map(|f| f.value.as_str()).collect()
}

/// Fields of the saved file by name: value and state of the boxes.
fn stored(path: &Path, name: &str) -> (String, Vec<String>) {
    let doc = Document::open(path).unwrap();
    let form = doc.trailer().unwrap().get("Root").unwrap().get("AcroForm").unwrap();
    assert!(form.get("XFA").is_none(), "the other description of the form is out of date");
    let field =
        form.get("Fields").unwrap().items().into_iter().find(|f| f.get("T").unwrap().as_text().unwrap() == name);
    let field = field.unwrap();
    let boxes = field.get("Kids").map_or_else(|| vec![field.clone()], |k| k.items());
    let state = |b: &Obj| match b.get("AS") {
        Some(state) => state.as_name().unwrap(),
        None => String::from_utf8_lossy(&b.get("AP").unwrap().get("N").unwrap().stream().unwrap()).into_owned(),
    };
    (field.get("V").map(|v| v.print()).unwrap_or_default(), boxes.iter().map(state).collect())
}

/// Number of dark and coloured pixels in the area of a field.
fn ink(doc: &Opened, page: usize, field: &Field) -> usize {
    let width = doc.session.status().pages.entries[page].width as usize;
    let rgba = doc.draw_scaled(page, 1.0);
    let r = &field.rect;
    let (columns, rows) = (r.x0 as usize + 2..r.x1 as usize - 2, r.y0 as usize + 2..r.y1 as usize - 2);
    let pixels = rows.flat_map(|y| &rgba[(y * width + columns.start) * 4..(y * width + columns.end) * 4]);
    pixels.copied().collect::<Vec<u8>>().chunks(4).filter(|p| p[0] < 120 || p[1] < 120).count()
}

#[test]
fn fields_are_recognised() {
    let doc = Opened::file(&sample("form-read.pdf"));
    let page = details(&doc, 0);
    let kinds: Vec<&FieldKind> = page.fields.iter().map(|f| &f.kind).collect();
    let plain = FieldKind::Text { multiline: false, password: false, limit: None };
    let choice = |options: &[&str], multiple| FieldKind::Choice {
        options: options.iter().map(|o| (*o).to_owned()).collect(),
        selected: Vec::new(),
        editable: false,
        multiple,
    };
    assert_eq!(
        kinds,
        [
            &plain,
            &FieldKind::Text { multiline: true, password: false, limit: None },
            &FieldKind::Text { multiline: false, password: false, limit: Some(6) },
            &FieldKind::Check { on: false },
            &choice(&["Москва", "Санкт-Петербург"], false),
            &choice(&["Mo", "Di", "Mi"], true),
            &plain,
            &FieldKind::Radio { on: false },
            &FieldKind::Radio { on: false },
        ]
    );
    let locked = &page.fields[6];
    assert_eq!((locked.value.as_str(), locked.read_only, locked.font_size), ("fixed", true, None));
    assert!((page.fields[0].rect.y0 - 40.0).abs() < 0.01 && (page.fields[0].rect.x1 - 250.0).abs() < 0.01);
}

#[test]
fn forms_are_filled_in_and_saved() {
    let path = sample("form-fill.pdf");
    let doc = Opened::file(&path);
    let id = doc.ids()[0];
    let fields = details(&doc, 0).fields.clone();
    assert_eq!(ink(&doc, 0, &fields[0]), 0);
    let keys = doc.keys();

    let text = |t: &str| FieldValue::Text(t.into());
    doc.session.fill_field(id, fields[0].index, text("Иванова Анна"));
    let status = doc.wait("the name", |s| s.undo == Some(Action::FillForm));
    assert!(status.pages.entries.iter().zip(&keys).all(|(e, k)| e.key != *k), "the name is shown on both pages");
    for page in 0..2 {
        assert_eq!(values(&details(&doc, page).fields)[0], "Иванова Анна");
        assert!(ink(&doc, page, &fields[0]) > 100);
    }
    doc.session.undo();
    doc.wait("undo", |s| s.undo.is_none());
    assert_eq!((doc.keys(), ink(&doc, 0, &fields[0])), (keys, 0));
    doc.session.redo();

    doc.session.fill_field(id, fields[1].index, text("Первая строка\nи очень длинная вторая, которая не помещается"));
    doc.session.fill_field(id, fields[2].index, text("1234567890"));
    doc.session.fill_field(id, fields[3].index, FieldValue::Toggle);
    doc.session.fill_field(id, fields[4].index, FieldValue::Options(vec![1]));
    doc.session.fill_field(id, fields[5].index, FieldValue::Options(vec![2, 0]));
    doc.session.fill_field(id, fields[7].index, FieldValue::Toggle);
    doc.session.fill_field(id, fields[8].index, FieldValue::Toggle);
    // Nothing happens when a button that has to stay on is pressed again, or with an old value.
    doc.session.fill_field(id, fields[8].index, FieldValue::Toggle);
    doc.session.fill_field(id, fields[0].index, text("Иванова Анна"));
    assert!(doc.settle().is_empty());
    doc.session.save();
    doc.wait("saving", |s| !s.modified);

    let now = details(&doc, 0).fields.clone();
    assert_eq!(values(&now)[2..6], ["123456", "", "Санкт-Петербург", "Di\nMo"].map(|s| s.replace("Di\nMo", "Mi\nMo")));
    assert!(matches!(&now[5].kind, FieldKind::Choice { selected, .. } if *selected == [2, 0]));
    assert!(ink(&doc, 0, &fields[1]) > 300);

    assert_eq!(stored(&path, "agree"), ("/Ja".into(), vec!["Ja".into()]));
    assert_eq!(stored(&path, "size"), ("/M".into(), vec!["Off".into(), "M".into()]));
    assert_eq!(stored(&path, "city").0, "(spb)");
    let (days, look) = stored(&path, "days");
    assert_eq!(days.replace(' ', ""), "[(Mi)(Mo)]");
    assert_eq!(look[0].matches(" re f").count(), 2, "both lines are marked: {}", look[0]);
    let (_, code) = stored(&path, "code");
    assert_eq!(code[0].matches(" Tj").count(), 6, "every character has its own cell");
    let (_, notes) = stored(&path, "notes");
    assert!(notes[0].starts_with("q 0.9 g") && notes[0].matches(" Tj").count() >= 3, "{}", notes[0]);

    // Filling in again keeps the frame and replaces only the text.
    doc.session.fill_field(id, fields[1].index, text("a"));
    doc.wait("the change", |s| s.modified);
    doc.session.save();
    doc.wait("saving", |s| !s.modified);
    let (_, again) = stored(&path, "notes");
    assert_eq!((again[0].matches("0.9 g").count(), again[0].matches(" Tj").count()), (1, 1), "{}", again[0]);
}
