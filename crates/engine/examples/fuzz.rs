//! Random changes of texts and pictures on real files: `fuzz [--rounds N] [--seed N] FILE...`
//!
//! Looks for crashes and for changes that do not arrive on the page as they should. Every change is checked by
//! reading the page again. Most are taken back; some stay, or are undone and redone, so that later changes
//! build on them.

use std::collections::HashSet;
use std::path::PathBuf;

use koko_engine::content::{
    Align, CharStyle, Editor, Frame, NewChar, PageModel, TextBlock, find_blocks, find_lines, layout, read_page,
};
use koko_mupdf::sysfont::system_fonts;
use koko_mupdf::{Document, LIST_ANNOTS, Matrix, Point};

/// Small pseudo-random generator (xorshift), so that every run can be repeated.
struct Random(u64);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below.max(1) as u64) as usize
    }
    fn real(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.next(10_000) as f32 / 10_000.0
    }
}

fn letters(text: impl IntoIterator<Item = char>) -> String {
    let skip = |c: &char| {
        c.is_whitespace() || c.is_control() || matches!(c, '-' | '\u{2010}' | '\u{ad}' | '\u{200b}'..='\u{200f}')
    };
    text.into_iter().filter(|c| !skip(c)).collect()
}

const WORDS: &[&str] = &[
    "слово",
    "a",
    " ",
    "Ещё раз, ",
    "\n",
    "№ 5",
    "fi",
    "\n\n",
    "ё",
    "длинноеслововкоторомнетниодногопробела",
    "漢字",
    "—",
];

fn change(random: &mut Random, block: &TextBlock) -> (Vec<NewChar>, Frame) {
    let mut chars = block.unchanged();
    let mut frame = block.frame();
    for _ in 0..=random.next(3) {
        let (a, b) = (random.next(chars.len() + 1), random.next(chars.len() + 1));
        let range = a.min(b)..a.max(b).min(a.min(b) + 40);
        match random.next(9) {
            0 => drop(chars.drain(range)),
            1 => chars.clear(),
            2 => {
                for c in &mut chars[range] {
                    c.style.color = Some([random.next(256) as u8, 0, 200]);
                }
            }
            3 => {
                let size = random.real(3.0, 40.0);
                chars[range].iter_mut().for_each(|c| c.style.size = Some(size));
            }
            4 => {
                let face = random.next(system_fonts().faces().len());
                if system_fonts().faces()[face].embeddable {
                    chars[range].iter_mut().for_each(|c| c.style.face = Some(face));
                }
            }
            5 => frame.offset = Point::new(random.real(-50.0, 50.0), random.real(-50.0, 50.0)),
            6 => {
                frame.right = frame.left + random.real(20.0, 500.0);
                frame.wraps = true;
            }
            7 => frame.align = [Align::Left, Align::Center, Align::Right, Align::Justify][random.next(4)],
            _ => {
                let style = chars.get(a).map_or(CharStyle::like(block.glyph_near(0)), |c| c.style.clone());
                let word = WORDS[random.next(WORDS.len())];
                chars.splice(a..a, word.chars().map(|c| NewChar { c, keep: None, style: style.clone() }));
            }
        }
    }
    (chars, frame)
}

fn count_letters(page: &PageModel) -> usize {
    letters(page.glyphs.iter().flat_map(|g| g.glyph.text().collect::<Vec<_>>())).chars().count()
}

/// Letters of our own fonts that would stay invisible. `own` collects the fonts that were not there before.
fn invisible(doc: &Document, before: &PageModel, after: &PageModel, own: &mut HashSet<i32>) -> String {
    let known: HashSet<Option<i32>> = before.fonts.iter().map(|f| f.object).collect();
    own.extend(after.fonts.iter().filter(|f| !known.contains(&f.object)).filter_map(|f| f.object));
    let mut missing = String::new();
    for (number, font) in after.fonts.iter().enumerate() {
        let Some(object) = font.object.filter(|o| own.contains(o)) else { continue };
        let loaded = doc.load_font(&doc.object(object).unwrap(), None).unwrap();
        let glyphs = after.glyphs.iter().filter(|g| after.shows[g.show].state.font == Some(number));
        missing.extend(
            glyphs
                .filter(|g| !loaded.has_shape(g.glyph.cid))
                .flat_map(|g| g.glyph.text().collect::<Vec<_>>())
                .filter(|c| !c.is_whitespace() && !('\u{200b}'..='\u{200f}').contains(c)),
        );
    }
    missing
}

fn main() {
    let (mut files, mut rounds, mut seed) = (Vec::new(), 20usize, 1u64);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--rounds" => rounds = args.next().unwrap().parse().unwrap(),
            "--seed" => seed = args.next().unwrap().parse().unwrap(),
            _ => files.push(PathBuf::from(arg)),
        }
    }
    let mut random = Random(seed * 0x9E37_79B9_7F4A_7C15);
    let (mut texts, mut pictures, mut bad) = (0, 0, 0);
    for file in &files {
        let name = file.file_stem().unwrap().to_string_lossy().into_owned();
        let Ok(doc) = Document::open(file) else { continue };
        doc.enable_journal().unwrap();
        let mut editor = Editor::default();
        let pages = doc.page_count().unwrap();
        let mut own = HashSet::new();
        for _ in 0..rounds {
            let index = random.next(pages);
            let page = read_page(&doc, index).unwrap();
            let before = count_letters(&page);
            let lines = find_lines(&page);
            let blocks = if random.next(2) == 0 {
                find_blocks(&page, &lines)
            } else {
                lines.iter().filter(|l| !l.hidden).map(|l| TextBlock::from_line(l.clone())).collect()
            };
            if !blocks.is_empty() {
                let block = &blocks[random.next(blocks.len())];
                let (chars, frame) = change(&mut random, block);
                let state = random.0;
                doc.begin_operation("fuzz").unwrap().leave_open();
                let result = layout(&doc, &page, block, &chars, &frame, &mut editor.fonts)
                    .and_then(|r| editor.apply(&doc, index, &page, &r.change).map(|()| r));
                let problem = match result {
                    Err(e) => Some(e.to_string()),
                    Ok(result) => {
                        let after = read_page(&doc, index).unwrap();
                        let old = letters(
                            block
                                .lines
                                .iter()
                                .flat_map(|l| &l.glyphs)
                                .flat_map(|g| page.glyphs[g.glyph].glyph.text().collect::<Vec<_>>()),
                        );
                        let new = letters(chars.iter().map(|c| c.c)).chars().count()
                            - letters(result.missing.iter().copied()).chars().count();
                        let expected = before - old.chars().count() + new;
                        // Copies for a bold look and hyphens that come and go make exact counts impossible.
                        let shadows: usize = block.lines.iter().flat_map(|l| &l.glyphs).map(|g| g.shadows.len()).sum();
                        let found = count_letters(&after);
                        let drawn = doc.page_list(index, LIST_ANNOTS, None).and_then(|list| {
                            let mut pixels = vec![0; 60 * 80 * 4];
                            list.render(&Matrix::scale(0.1, 0.1), 0, 0, 60, 80, &mut pixels, None)
                        });
                        if let Err(e) = drawn {
                            Some(format!("cannot be drawn: {e}"))
                        } else if found.abs_diff(expected) > shadows {
                            Some(format!("{found} letters instead of {expected} ({shadows} copies)"))
                        } else {
                            let hidden = invisible(&doc, &page, &after, &mut own);
                            (!hidden.is_empty()).then(|| format!("invisible letters: {hidden}"))
                        }
                    }
                };
                let stays = problem.is_none() && random.next(3) == 0;
                if stays {
                    doc.end_operation().unwrap()
                } else {
                    doc.abandon_operation().unwrap()
                }
                texts += 1;
                if let Some(problem) = problem {
                    bad += 1;
                    let text: String = chars.iter().map(|c| c.c).collect();
                    println!(
                        "{name} page {}: {problem}; state {state}\n   {:?}\n   {text:?} {frame:?}",
                        index + 1,
                        block.text()
                    );
                }
            }
            if doc.undo_state().unwrap().0 > 0 && random.next(4) == 0 {
                doc.undo().unwrap();
                if random.next(2) == 0 {
                    doc.redo().unwrap();
                }
            }
            let page = read_page(&doc, index).unwrap();
            if !page.images.is_empty() {
                let number = random.next(page.images.len());
                doc.begin_operation("fuzz").unwrap().leave_open();
                let movement = Matrix::new(
                    random.real(0.2, 2.0),
                    0.0,
                    0.0,
                    random.real(0.2, 2.0),
                    random.real(-90.0, 90.0),
                    random.real(-90.0, 90.0),
                );
                let wanted = page.images[number].matrix.then(&movement);
                let problem = match editor.place_picture(&doc, index, &page, number, &wanted) {
                    Err(e) => Some(e.to_string()),
                    Ok(()) => {
                        let after = read_page(&doc, index).unwrap();
                        let close = |m: &Matrix| {
                            [
                                m.a - wanted.a,
                                m.b - wanted.b,
                                m.c - wanted.c,
                                m.d - wanted.d,
                                m.e - wanted.e,
                                m.f - wanted.f,
                            ]
                            .iter()
                            .all(|d| d.abs() < 0.05)
                        };
                        if after.images.len() != page.images.len() {
                            Some(format!("{} pictures instead of {}", after.images.len(), page.images.len()))
                        } else if !after.images.iter().any(|i| close(&i.matrix)) {
                            Some(format!("the picture is not where it should be: {wanted:?}"))
                        } else {
                            None
                        }
                    }
                };
                doc.abandon_operation().unwrap();
                pictures += 1;
                if let Some(problem) = problem {
                    bad += 1;
                    println!("{name} page {}, picture {number}: {problem}", index + 1);
                }
            }
        }
    }
    println!("{texts} changed texts, {pictures} moved pictures, {bad} problems");
}
