//! Edits a line in a copy of a file and saves it: `edit_file SOURCE TARGET PAGE LINE OLD NEW`.
use koko_engine::content::{Align, Editor, diff_line, find_lines, read_page, replace_line};
use koko_mupdf::Document;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let target = std::path::Path::new(&args[2]);
    std::fs::copy(&args[1], target).unwrap();
    let doc = Document::open(target).unwrap();
    doc.enable_journal().unwrap();
    let page = args[3].parse::<usize>().unwrap() - 1;
    let model = read_page(&doc, page).unwrap();
    let lines = find_lines(&model);
    let line = lines.iter().find(|l| l.text().contains(&args[4])).expect("line not found");
    let mut editor = Editor::default();
    let chars = diff_line(line, &line.text().replace(&args[5], &args[6]));
    let change = replace_line(&doc, &model, line, &chars, Align::Left, &mut editor.fonts).unwrap();
    doc.operation("edit", |d| editor.apply(d, page, &model, &change.change)).unwrap();
    let added = doc.save_changes(target, None).unwrap();
    println!("{}: added {added} bytes, substitutes {:?}", target.display(), change.substitutes);
}
