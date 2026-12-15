//! Checks the content editor on real files.
//!
//! `cargo run --release -p koko-engine --example probe -- [--lines] [--out DIR] [--pages N] FILE...`
//!
//! For every page it compares glyph positions with MuPDF's own text extraction, then replaces a word in
//! one line and verifies that nothing outside this line changed. With `--out` it writes pictures of the
//! line before and after the edit, with `--lines` it prints the recognised lines.

use std::path::{Path, PathBuf};
use std::time::Instant;

use koko_engine::content::{Align, Editor, Line, PageModel, diff_line, find_lines, read_page, replace_line};
use koko_mupdf::{Document, LIST_ANNOTS, LIST_WIDGETS, Matrix, PageInfo, Rect};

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
    line: String,
    expected: String,
    outside: usize,
    outside_area: Rect,
    safe: Rect,
    substitutes: Vec<String>,
    problem: Option<String>,
}

/// Replaces a word in the middle of the line and checks the result.
fn try_edit(
    doc: &Document,
    index: usize,
    info: &PageInfo,
    model: &PageModel,
    line: &Line,
    editor: &mut Editor,
    out: Option<(&Path, &str)>,
) -> EditReport {
    let text = line.text();
    let words: Vec<&str> = text.split(' ').collect();
    let at = words.iter().enumerate().skip(words.len() / 2).find(|(_, w)| w.chars().count() > 2).map_or(0, |(i, _)| i);
    let mut new_words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    new_words[at] = "Замена-42".into();
    let expected = new_words.join(" ");

    let before = render(doc, index, info);
    let chars = diff_line(line, &expected);
    doc.begin_operation("probe").unwrap();
    let mut report = EditReport {
        line: text.clone(),
        expected: expected.clone(),
        outside: 0,
        outside_area: Rect::EMPTY,
        safe: Rect::EMPTY,
        substitutes: vec![],
        problem: None,
    };
    let mut affected = info.to_view.apply_rect(&line.bounds());
    match replace_line(doc, model, line, &chars, Align::Left, &mut editor.fonts)
        .and_then(|change| editor.apply(doc, index, model, &change.change).map(|()| change))
    {
        Ok(change) => {
            affected = affected.union(&info.to_view.apply_rect(&change.change.bounds));
            report.substitutes = change.substitutes;
            if !change.missing.is_empty() {
                report.problem = Some(format!("no font for {:?}", change.missing));
            }
        }
        Err(e) => report.problem = Some(e.to_string()),
    }

    let after = render(doc, index, info);
    let safe = affected.expand(2.0 + line.size * 0.35);
    report.safe = safe;
    for y in 0..before.height {
        for x in 0..before.width {
            let i = (y * before.width + x) * 4;
            let (px, py) = (x as f32 / SCALE, y as f32 / SCALE);
            let inside = px >= safe.x0 && px <= safe.x1 && py >= safe.y0 && py <= safe.y1;
            if !inside && before.rgba[i..i + 4] != after.rgba[i..i + 4] {
                report.outside += 1;
                report.outside_area.include(koko_mupdf::Point::new(px, py));
            }
        }
    }
    if report.problem.is_none() {
        let again = find_lines(&read_page(doc, index).unwrap());
        let squeeze = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let wanted = squeeze(&expected);
        if !again.iter().any(|l| squeeze(&l.text()) == wanted) {
            let close = again.iter().map(Line::text).find(|t| t.contains("Замена") || t.contains("-42"));
            report.problem = Some(format!("line not found after the edit, got {close:?}"));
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
            let elapsed = start.elapsed();
            let (found, total, missing) = compare_text(&doc, index, &model, &info);
            all_found += found;
            all_total += total;
            println!(
                "  page {:>3}: {:>5} glyphs, {:>4} lines, {:>3} images, text match {found}/{total}, {:.1} ms{}",
                index + 1,
                model.glyphs.len(),
                lines.len(),
                model.images.len(),
                elapsed.as_secs_f64() * 1e3,
                if missing.is_empty() { String::new() } else { format!("  missing: {}", missing.join("; ")) }
            );
            if print_lines {
                for line in &lines {
                    println!(
                        "      [{:>5.1}] {}{}",
                        line.size,
                        if line.hidden { "(hidden) " } else { "" },
                        line.text()
                    );
                }
            }
            let candidates: Vec<&Line> = lines
                .iter()
                .filter(|l| !l.hidden && l.chars.iter().filter(|c| c.glyph.is_some()).count() >= 8)
                .collect();
            for pick in [candidates.len() / 3, candidates.len() * 4 / 5] {
                let Some(line) = candidates.get(pick) else { continue };
                let label = format!("{name}-p{}-{pick}", index + 1);
                let target = out_dir.as_deref().map(|d| (d, label.as_str()));
                let report = try_edit(&doc, index, &info, &model, line, &mut editor, target);
                edits += 1;
                if report.problem.is_some() || report.outside > 0 {
                    bad += 1;
                    println!("      EDIT {:?} -> {:?}", report.line, report.expected);
                    println!("           allowed {:?}, changed {:?}", report.safe, report.outside_area);
                    println!(
                        "           pixels changed outside: {}; problem: {:?}; substitutes: {:?}",
                        report.outside, report.problem, report.substitutes
                    );
                }
            }
        }
    }
    println!("text: {all_found}/{all_total} characters in place; edits: {edits}, with problems: {bad}");
}
