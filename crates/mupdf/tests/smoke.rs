//! Rendering, text extraction and fonts of a small document built from scratch.

mod common;

use common::sample;
use kokodoc_mupdf::{Document, Matrix, Rect};

#[test]
fn renders_page_and_reads_text() {
    let doc = sample();
    assert_eq!(doc.page_count().unwrap(), 1);
    let info = doc.page_info(0).unwrap();
    assert_eq!((info.width, info.height, info.rotate), (595.0, 842.0, 0));

    let list = doc.page_list(0, 0, None).unwrap();
    assert_eq!((list.stats().paths, list.stats().texts), (1, 1));
    let (w, h) = (595, 842);
    let mut rgba = vec![0u8; w * h * 4];
    list.render(&Matrix::IDENTITY, 0, 0, w, h, &mut rgba, None).unwrap();
    let pixel = |x: usize, y: usize| &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
    assert_eq!(pixel(125, 842 - 125), [0, 0, 0, 255], "inside the square");
    assert_eq!(pixel(10, 10), [255, 255, 255, 255], "paper");

    let text = doc.page_text(0, None).unwrap();
    assert_eq!(text.chars.iter().map(|c| c.c).collect::<String>(), "Hello");
    let first = text.chars[0].quad.bounds();
    assert!(Rect::new(70.0, 110.0, 95.0, 150.0).contains(first.center()), "{first:?}");
}

#[test]
fn tiles_match_the_whole_page() {
    let doc = sample();
    let list = doc.page_list(0, 0, None).unwrap();
    let m = Matrix::scale(1.5, 1.5);
    let (w, h) = (893, 1263);
    let mut whole = vec![0u8; w * h * 4];
    list.render(&m, 0, 0, w, h, &mut whole, None).unwrap();
    let (tx, ty, tw, th) = (100usize, 150usize, 200usize, 130usize);
    let mut tile = vec![0u8; tw * th * 4];
    list.render(&m, tx as i32, ty as i32, tw, th, &mut tile, None).unwrap();
    for y in 0..th {
        let a = &tile[y * tw * 4..(y + 1) * tw * 4];
        let b = &whole[((y + ty) * w + tx) * 4..((y + ty) * w + tx + tw) * 4];
        assert_eq!(a, b, "row {y}");
    }
}

#[test]
fn fonts_decode_and_encode() {
    let doc = sample();
    let resources = doc.page_object(0).unwrap().get_inheritable("Resources").unwrap();
    let font = doc.load_font(&resources.get("Font").unwrap().get("F1").unwrap(), Some(&resources)).unwrap();
    let glyphs = font.decode(b"Hi ").unwrap();
    assert_eq!(glyphs.iter().flat_map(|g| g.text()).collect::<String>(), "Hi ");
    assert!(glyphs[2].word_space && (glyphs[0].width - 0.722).abs() < 1e-3);
    assert!(font.has_shape(glyphs[0].cid));
    assert!(font.code_table().unwrap().iter().any(|g| g.unicode[0] == 'H' as u32 && g.code == 72));
}

#[test]
fn errors_are_reported() {
    let error = Document::open(std::path::Path::new(r"C:\no\such\file.pdf")).err().unwrap();
    assert!(error.message.contains("cannot open file"), "{error}");
    assert!(Document::open_memory(b"this is not a pdf".to_vec().into()).is_err());
}
