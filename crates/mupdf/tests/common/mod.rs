//! Helpers shared by the integration tests.

#![allow(dead_code)]

use koko_mupdf::{Document, Encryption, SaveOptions};

/// A one-page document showing "Hello" in Helvetica and a black square.
pub fn sample() -> Document {
    let doc = Document::create().unwrap();
    add_page(&doc);
    doc
}

/// Appends such a page to a document with a flat page tree.
pub fn add_page(doc: &Document) {
    let content = b"0 0 0 rg 100 100 50 50 re f BT /F1 24 Tf 72 700 Td (Hello) Tj ET";
    let font = doc.new_dict().unwrap();
    for (k, v) in [("Type", "Font"), ("Subtype", "Type1"), ("BaseFont", "Helvetica"), ("Encoding", "WinAnsiEncoding")] {
        font.set(k, &doc.new_name(v).unwrap()).unwrap();
    }
    let fonts = doc.new_dict().unwrap();
    fonts.set("F1", &doc.add_object(&font).unwrap()).unwrap();
    let resources = doc.new_dict().unwrap();
    resources.set("Font", &fonts).unwrap();

    let pages = doc.trailer().unwrap().get("Root").unwrap().get("Pages").unwrap();
    let page = doc.new_dict().unwrap();
    page.set("Type", &doc.new_name("Page").unwrap()).unwrap();
    page.set("Parent", &pages).unwrap();
    page.set("Resources", &resources).unwrap();
    let mediabox = doc.new_array().unwrap();
    for v in [0.0, 0.0, 595.0, 842.0] {
        mediabox.push(&doc.new_real(v).unwrap()).unwrap();
    }
    page.set("MediaBox", &mediabox).unwrap();
    page.set("Contents", &doc.add_stream(content, None, false).unwrap()).unwrap();
    let kids = pages.get("Kids").unwrap();
    kids.push(&doc.add_object(&page).unwrap()).unwrap();
    pages.set("Count", &doc.new_int(kids.len() as i64).unwrap()).unwrap();
}

pub fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("koko-mupdf-tests");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

pub fn full_save() -> SaveOptions {
    SaveOptions { garbage: 3, compress: true, use_object_streams: false, encryption: Encryption::Keep }
}
