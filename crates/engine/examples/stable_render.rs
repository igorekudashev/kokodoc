//! Draws a page before and after an edit and reports differences: `stable_render FILE PAGE LINE OLD NEW`.
use koko_engine::content::{Align, Editor, diff_line, find_lines, read_page, replace_line};
use koko_mupdf::{Document, Matrix};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let doc = Document::open(args[1].as_ref()).unwrap();
    let page = args[2].parse::<usize>().unwrap() - 1;
    let info = doc.page_info(page).unwrap();
    let (w, h) = ((info.width * 2.0).ceil() as usize, (info.height * 2.0).ceil() as usize);
    let draw = || {
        let mut rgba = vec![0u8; w * h * 4];
        doc.page_list(page, 3, None).unwrap().render(&Matrix::scale(2.0, 2.0), 0, 0, w, h, &mut rgba, None).unwrap();
        rgba
    };
    let report = |name: &str, a: &[u8], b: &[u8]| {
        let mut rows = std::collections::BTreeMap::<usize, (usize, u8)>::new();
        for (i, (p, q)) in a.chunks(4).zip(b.chunks(4)).enumerate().filter(|(_, (p, q))| p != q) {
            let _ = i;
            let row = rows.entry(i / w / 2 / 8 * 8).or_default();
            row.0 += 1;
            row.1 = row.1.max(p.iter().zip(q).map(|(x, y)| x.abs_diff(*y)).max().unwrap());
        }
        println!("{name}: rows (points -> count, largest difference) {rows:?}");
    };
    let before = draw();
    let model = read_page(&doc, page).unwrap();
    report("after reading the page", &before, &draw());
    let mut editor = Editor::default();
    let lines = find_lines(&model);
    let line = lines.iter().find(|l| l.text().contains(&args[3])).unwrap();
    let chars = diff_line(line, &line.text().replace(&args[4], &args[5]));
    let change = replace_line(&doc, &model, line, &chars, Align::Left, &mut editor.fonts).unwrap();
    report("after choosing fonts", &before, &draw());
    editor.apply(&doc, page, &model, &change.change).unwrap();
    report("after the edit", &before, &draw());
}
