//! Checks the content editor on real files.
//!
//! `cargo run --release -p kokodoc-engine --example probe -- [--lines] [--out DIR] [--pages N] FILE...`
//!
//! For every page it compares glyph positions with MuPDF's own text extraction, makes sure that laying out
//! unchanged paragraphs changes nothing, then replaces a word in some lines and paragraphs and verifies that
//! nothing outside of them changed. With `--out` it writes pictures of the text before and after the edit,
//! with `--lines` it prints the recognised paragraphs.

use std::path::{Path, PathBuf};
use std::time::Instant;

use kokodoc_engine::content::{Editor, Frame, PageModel, TextBlock, find_blocks, find_lines, layout, read_page};
use kokodoc_mupdf::{Document, LIST_ANNOTS, LIST_WIDGETS, Matrix, PageInfo, Rect};

const SCALE: f32 = 2.0;

struct Picture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

fn render(doc: &Document, page: usize, info: &PageInfo) -> Picture {
    let (width, height) = ((info.width * SCALE).ceil() as usize, (info.height * SCALE).ceil() as usize);
    let mut rgba = vec![0; width * height * 4];
    let list = doc.page_list(page, LIST_ANNOTS | LIST_WIDGETS, None).unwrap();
    list.render(&Matrix::scale(SCALE, SCALE), 0, 0, width, height, &mut rgba, None).unwrap();
    Picture { width, height, rgba }
}

fn save_png(path: &Path, picture: &Picture, area: &Rect) {
    let clamp = |v: f32, max: usize| (v.max(0.0) as usize).min(max);
    let (x0, x1) = (clamp(area.x0 * SCALE, picture.width), clamp(area.x1 * SCALE, picture.width));
    let (y0, y1) = (clamp(area.y0 * SCALE, picture.height), clamp(area.y1 * SCALE, picture.height));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut data = Vec::new();
    for y in y0..y1 {
        data.extend_from_slice(&picture.rgba[(y * picture.width + x0) * 4..(y * picture.width + x1) * 4]);
    }
    let file = std::fs::File::create(path).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), (x1 - x0) as u32, (y1 - y0) as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header().unwrap().write_image_data(&data).unwrap();
}

/// Share of MuPDF's characters that the model has at the same place.
fn compare_text(doc: &Document, index: usize, model: &PageModel, info: &PageInfo) -> (usize, usize, Vec<String>) {
    let text = doc.page_text(index, None).unwrap();
    type Cell = Vec<(f32, f32, Vec<char>)>;
    let mut cells: std::collections::HashMap<(i32, i32), Cell> = Default::default();
    for g in &model.glyphs {
        let center = g.quad.transform(&info.to_view).bounds().center();
        let chars = g.glyph.text().collect();
        cells.entry((center.x as i32 / 8, center.y as i32 / 8)).or_default().push((center.x, center.y, chars));
    }
    let (mut found, mut total, mut missing) = (0, 0, Vec::new());
    for ch in text.chars.iter().filter(|c| !c.c.is_whitespace()) {
        total += 1;
        let b = ch.quad.bounds();
        let (c, tolerance) = (b.center(), 0.2 * b.height().max(b.width()).max(1.0));
        let (cx, cy) = (c.x as i32 / 8, c.y as i32 / 8);
        let hit = (-1..=1).flat_map(|dx| (-1..=1).map(move |dy| (cx + dx, cy + dy))).any(|cell| {
            cells.get(&cell).is_some_and(|list| {
                list.iter().any(|(x, y, chars)| {
                    (x - c.x).abs() < tolerance.max(chars.len() as f32 * 3.0 * f32::from(chars.len() > 1))
                        && (y - c.y).abs() < tolerance.max(2.0)
                        && (chars.contains(&ch.c) || chars.contains(&char::REPLACEMENT_CHARACTER))
                })
            })
        });
        if hit {
            found += 1;
        } else if missing.len() < 5 {
            missing.push(format!("{:?} at {:.0},{:.0}", ch.c, c.x, c.y));
        }
    }
    (found, total, missing)
}

struct EditReport {
    before: String,
    expected: String,
    outside: usize,
    outside_area: Rect,
    safe: Rect,
    substitutes: Vec<String>,
    problem: Option<String>,
}

/// Text without spaces and hyphens, which depend on where lines end.
fn letters(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace() && !matches!(c, '-' | '\u{2010}' | '\u{ad}')).collect()
}

/// Replaces a word in the middle of a block and checks the result.
fn try_edit(
    doc: &Document,
    index: usize,
    info: &PageInfo,
    model: &PageModel,
    block: &TextBlock,
    editor: &mut Editor,
    out: Option<(&Path, &str)>,
) -> EditReport {
    let text = block.text();
    let words: Vec<&str> = text.split(' ').collect();
    let at = words.iter().enumerate().skip(words.len() / 2).find(|(_, w)| w.chars().count() > 2).map_or(0, |(i, _)| i);
    let mut new_words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    new_words[at] = if block.wraps { "Замена-42 и ещё слово" } else { "Замена-42" }.into();
    let expected = new_words.join(" ");

    let before = render(doc, index, info);
    doc.begin_operation("probe").unwrap().leave_open();
    let mut report = EditReport {
        before: text.clone(),
        expected: expected.clone(),
        outside: 0,
        outside_area: Rect::EMPTY,
        safe: Rect::EMPTY,
        substitutes: vec![],
        problem: None,
    };
    let mut affected = info.to_view.apply_rect(&block.quad().bounds());
    match layout(doc, model, block, &block.diff(&expected), &block.frame(), &mut editor.fonts)
        .and_then(|result| editor.apply(doc, index, model, &result.change).map(|()| result))
    {
        Ok(result) => {
            affected = affected.union(&info.to_view.apply_rect(&result.change.bounds));
            report.substitutes = result.substitutes;
            if !result.missing.is_empty() {
                report.problem = Some(format!("no font for {:?}", result.missing));
            }
        }
        Err(e) => report.problem = Some(e.to_string()),
    }

    let after = render(doc, index, info);
    let safe = affected.expand(2.0 + block.size * 0.35);
    report.safe = safe;
    for y in 0..before.height {
        for x in 0..before.width {
            let i = (y * before.width + x) * 4;
            let (px, py) = (x as f32 / SCALE, y as f32 / SCALE);
            let inside = px >= safe.x0 && px <= safe.x1 && py >= safe.y0 && py <= safe.y1;
            if !inside && before.rgba[i..i + 4] != after.rgba[i..i + 4] {
                report.outside += 1;
                report.outside_area.include(kokodoc_mupdf::Point::new(px, py));
            }
        }
    }
    if report.problem.is_none() {
        let again = read_page(doc, index).unwrap();
        // Lines below each other at the place of the block.
        let here: String = find_lines(&again)
            .iter()
            .filter(|l| {
                let middle = info.to_view.apply_rect(&l.bounds()).center();
                l.dir == block.dir
                    && middle.y > affected.y0
                    && middle.y < affected.y1
                    && middle.x > affected.x0
                    && middle.x < affected.x1
            })
            .map(|l| letters(&l.text()))
            .collect();
        if !here.contains(&letters(&expected)) {
            report.problem = Some(format!("the text reads differently after the edit: {here:?}"));
        }
    }
    if let Some((dir, name)) = out {
        let area = safe.expand(12.0);
        save_png(&dir.join(format!("{name}-before.png")), &before, &area);
        save_png(&dir.join(format!("{name}-after.png")), &after, &area);
    }
    doc.abandon_operation().unwrap();
    report
}

/// Sets all lines of a paragraph anew; returns how many of them begin with the same word as before.
fn same_breaks(doc: &Document, model: &PageModel, block: &TextBlock, editor: &mut Editor) -> (usize, usize) {
    // Any change of the shape does that.
    let frame = Frame { pitch: block.pitch + 1e-3, ..block.frame() };
    let result = layout(doc, model, block, &block.unchanged(), &frame, &mut editor.fonts).unwrap();
    let same = block.starts.iter().filter(|s| result.lines.iter().any(|l| l.chars.start == **s)).count();
    if same < block.starts.len() && std::env::var_os("BREAKS").is_some() {
        println!(
            "      BREAKS {:?} {}/{} column {:.1}..{:.1} size {:.1}",
            block.align,
            same - 1,
            block.starts.len() - 1,
            block.left,
            block.right,
            block.size
        );
        let chars = block.unchanged();
        for (i, line) in result.lines.iter().enumerate() {
            let text: String = line.chars.clone().map(|i| chars[i].c).collect();
            let old = block.lines.get(i).map(|l| (l.width(), l.text())).unwrap_or_default();
            println!("        {:>6.1} {:<60} | {:>6.1} {}", line.edges.last().unwrap(), text, old.0, old.1);
        }
    }
    (same - 1, block.starts.len() - 1)
}

fn main() {
    let mut files = Vec::new();
    let (mut print_lines, mut out_dir, mut max_pages) = (false, None::<PathBuf>, 12usize);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lines" => print_lines = true,
            "--out" => out_dir = args.next().map(PathBuf::from),
            "--pages" => max_pages = args.next().and_then(|n| n.parse().ok()).unwrap_or(max_pages),
            _ => files.push(PathBuf::from(arg)),
        }
    }
    if let Some(dir) = &out_dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (mut all_found, mut all_total, mut edits, mut bad) = (0, 0, 0, 0);
    let (mut kept, mut breaks, mut disturbed) = (0, 0, 0);
    for file in &files {
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        let doc = match Document::open(file) {
            Ok(d) => d,
            Err(e) => {
                println!("{name}: cannot open: {e}");
                continue;
            }
        };
        doc.enable_journal().unwrap();
        let mut editor = Editor::default();
        let pages = doc.page_count().unwrap();
        println!("== {name}: {pages} pages");
        for index in 0..pages.min(max_pages) {
            let info = doc.page_info(index).unwrap();
            let start = Instant::now();
            let model = read_page(&doc, index).unwrap();
            let lines = find_lines(&model);
            let blocks = find_blocks(&model, &lines);
            let elapsed = start.elapsed();
            let (found, total, missing) = compare_text(&doc, index, &model, &info);
            all_found += found;
            all_total += total;
            println!(
                "  page {:>3}: {:>5} glyphs, {:>4} lines, {:>3} blocks, {:>3} images, text match {found}/{total}, {:.1} ms{}",
                index + 1,
                model.glyphs.len(),
                lines.len(),
                blocks.len(),
                model.images.len(),
                elapsed.as_secs_f64() * 1e3,
                if missing.is_empty() { String::new() } else { format!("  missing: {}", missing.join("; ")) }
            );
            for block in &blocks {
                if print_lines {
                    println!(
                        "      [{:>5.1}] {:?} {}: {}",
                        block.size,
                        block.align,
                        block.lines.len(),
                        block.lines.iter().map(|l| l.text()).collect::<Vec<_>>().join(" / ")
                    );
                }
                let same = layout(&doc, &model, block, &block.unchanged(), &block.frame(), &mut editor.fonts).unwrap();
                if !same.change.remove.is_empty() || !same.change.runs.is_empty() {
                    disturbed += 1;
                    println!("      DISTURBED {:?}", block.text());
                }
                if block.wraps {
                    let (same, all) = same_breaks(&doc, &model, block, &mut editor);
                    kept += same;
                    breaks += all;
                }
            }
            let long = |b: &&TextBlock| b.chars.iter().filter(|c| c.place.is_some()).count() >= 8;
            let single: Vec<TextBlock> =
                lines.iter().filter(|l| !l.hidden).map(|l| TextBlock::from_line(l.clone())).collect();
            let single: Vec<&TextBlock> = single.iter().filter(long).collect();
            let wrapping: Vec<&TextBlock> = blocks.iter().filter(|b| b.wraps).collect();
            for (kind, list) in [("line", single), ("paragraph", wrapping)] {
                for pick in [list.len() / 3, list.len() * 4 / 5] {
                    let Some(block) = list.get(pick) else { continue };
                    let label = format!("{name}-p{}-{kind}{pick}", index + 1);
                    let target = out_dir.as_deref().map(|d| (d, label.as_str()));
                    let report = try_edit(&doc, index, &info, &model, block, &mut editor, target);
                    edits += 1;
                    if report.problem.is_some() || report.outside > 0 {
                        bad += 1;
                        println!("      EDIT of a {kind}: {:?} -> {:?}", report.before, report.expected);
                        println!("           allowed {:?}, changed {:?}", report.safe, report.outside_area);
                        println!(
                            "           pixels changed outside: {}; problem: {:?}; substitutes: {:?}",
                            report.outside, report.problem, report.substitutes
                        );
                    }
                }
            }
        }
    }
    println!(
        "text: {all_found}/{all_total} characters in place; edits: {edits}, with problems: {bad}; \
         disturbed without a change: {disturbed}; line breaks reproduced: {kept}/{breaks}"
    );
}
