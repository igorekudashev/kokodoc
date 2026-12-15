//! Edits a paragraph in a copy of a file and saves it: `edit_file SOURCE TARGET PAGE CONTAINS OLD NEW`.
use kokodoc_engine::content::{Editor, find_blocks, find_lines, layout, read_page};
use kokodoc_mupdf::Document;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let target = std::path::Path::new(&args[2]);
    std::fs::copy(&args[1], target).unwrap();
    let doc = Document::open(target).unwrap();
    doc.enable_journal().unwrap();
    let page = args[3].parse::<usize>().unwrap() - 1;
    let model = read_page(&doc, page).unwrap();
    let blocks = find_blocks(&model, &find_lines(&model));
    let block = blocks.iter().find(|b| b.text().contains(&args[4])).expect("text not found");
    let mut editor = Editor::default();
    let chars = block.diff(&block.text().replace(&args[5], &args[6]));
    let result = layout(&doc, &model, block, &chars, &block.frame(), &mut editor.fonts).unwrap();
    doc.operation("edit", |d| editor.apply(d, page, &model, &result.change)).unwrap();
    let added = doc.save_changes(target, None).unwrap();
    println!("{}: added {added} bytes, substitutes {:?}", target.display(), result.substitutes);
}
