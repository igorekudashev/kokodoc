//! Sample documents for the integration tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use koko_mupdf::{Document, Encryption, Obj, Result, SaveOptions};

pub fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("koko-engine-tests");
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
