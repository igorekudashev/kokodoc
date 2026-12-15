//! Prints glyph positions of the lines that contain a text: `dump_line FILE PAGE TEXT [OLD NEW]`.
//! With OLD and NEW the first such line is edited before printing.
use kokodoc_engine::content::{Editor, TextBlock, find_lines, layout, read_page};
use kokodoc_mupdf::Document;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let doc = Document::open(args[1].as_ref()).unwrap();
    let page = args[2].parse::<usize>().unwrap() - 1;
    let mut model = read_page(&doc, page).unwrap();
    if let [old, new] = &args[4..] {
        let mut editor = Editor::default();
        let lines = find_lines(&model);
        let line = lines.iter().find(|l| l.text().contains(&args[3])).unwrap();
        let block = TextBlock::from_line(line.clone());
        let chars = block.diff(&block.text().replace(old, new));
        let result = layout(&doc, &model, &block, &chars, &block.frame(), &mut editor.fonts).unwrap();
        editor.apply(&doc, page, &model, &result.change).unwrap();
        model = read_page(&doc, page).unwrap();
    }
    for line in find_lines(&model).iter().filter(|l| l.text().contains(&args[3])) {
        println!("{:?} size {} origin {:?}", line.text(), line.size, line.origin);
        for g in &line.glyphs {
            let p = &model.glyphs[g.glyph];
            let show = &model.shows[p.show];
            println!(
                "  {:>6.2} +{:<5.2} {:?} show {} item {} Tc {} Tw {} Tz {} font {:?} code {:X} {}",
                g.x,
                g.width,
                p.glyph.text().collect::<String>(),
                p.show,
                p.item,
                show.state.char_space,
                show.state.word_space,
                show.state.horizontal_scale,
                show.state.font_name,
                p.glyph.code,
                if g.shadows.is_empty() { "" } else { "shadowed" }
            );
        }
        let show = model.show_of(line.glyphs[0].glyph);
        let data = &model.scopes[show.scope].data;
        let end = (show.range.end + 600).min(data.len());
        println!("{}", String::from_utf8_lossy(&data[show.range.start.saturating_sub(200)..end]));
    }
}
