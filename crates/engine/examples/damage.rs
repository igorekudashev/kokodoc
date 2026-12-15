//! Opens, reads, changes and saves damaged copies of real files: `damage [--rounds N] [--seed N] FILE...`
//!
//! Every copy is handled by a process of its own, so that crashes and endless loops are noticed. The copies
//! that caused trouble or could not be opened or saved stay in the folder for temporary files.

mod shared;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kokodoc_engine::forms::FieldValue;
use kokodoc_engine::images::PictureSource;
use kokodoc_engine::objects::{EditChar, Grouping, TextEdit, TextTarget};
use kokodoc_engine::pages::PageKey;
use kokodoc_engine::pdf::Document;
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::search::Query;
use kokodoc_engine::session::{Action, Notice, Phase, Session};
use shared::{Random, jobs, read, report, run_all, run_apart, settle, wait};

/// Damages a file the way broken downloads, disks and programs do.
fn damage(data: &mut Vec<u8>, random: &mut Random) -> String {
    let size = data.len();
    let mut done = Vec::new();
    for _ in 0..=random.next(3) {
        let at = random.next(data.len());
        let longest = if random.next(2) == 0 { 40 } else { 4000 };
        let length = (random.next(longest) + 1).min(data.len() - at);
        match random.next(7) {
            0 => {
                data.truncate(at.max(200));
                done.push(format!("cut off at {at}"));
            }
            1 => {
                data[at..at + length].fill(0);
                done.push(format!("{length} zeros at {at}"));
            }
            2 => {
                for b in &mut data[at..at + length] {
                    *b = random.next(256) as u8;
                }
                done.push(format!("{length} random bytes at {at}"));
            }
            3 => {
                data.drain(at..at + length);
                done.push(format!("{length} bytes missing at {at}"));
            }
            4 => {
                let copy = data[at..at + length].to_vec();
                let to = random.next(data.len());
                data.splice(to..to, copy);
                done.push(format!("{length} bytes twice, at {to}"));
            }
            // Wrong numbers: lengths, offsets and references lead to unexpected places.
            _ => {
                let digits: Vec<usize> =
                    (at..(at + 2000).min(data.len())).filter(|&i| data[i].is_ascii_digit()).collect();
                for _ in 0..1 + random.next(4) {
                    if let Some(&i) = digits.get(random.next(digits.len())) {
                        data[i] = b'0' + random.next(10) as u8;
                    }
                }
                done.push(format!("other digits near {at}"));
            }
        }
        if data.len() < 300 {
            break;
        }
    }
    format!("{size} bytes: {}", done.join(", "))
}

fn draw(session: &Session, renderer: &Renderer, key: PageKey) -> Result<(), String> {
    let id = TileId::new(key, 0.3, 0, 0, 180, 250);
    renderer.set_wanted(session.shared(), vec![id]);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if renderer.take_results().iter().any(|t| t.id == id) || renderer.failure(key).is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Err("a page is drawn forever".into())
}

/// Does with a file what a user could do.
fn use_file(path: &Path, seed: u64) -> Result<String, String> {
    let mut random = Random(seed | 1);
    let renderer = Renderer::new(|| {});
    let session = Session::open(path, &renderer, Arc::new(|| {}));
    if !wait(&session, |s| s.phase != Phase::Opening) {
        return Err("opening takes forever".into());
    }
    match session.status().phase {
        Phase::Ready => {}
        Phase::Failed(reason) => return Ok(format!("refused: {reason}")),
        _ => return Ok("asks for a password".into()),
    }
    settle(&session)?;
    let search = session.search(Query::new("the").unwrap(), 0);
    for round in 0..6 {
        let pages = session.status().pages;
        let entry = pages.entries[random.next(pages.len())];
        draw(&session, &renderer, entry.key)?;
        let grouping = if round % 2 == 0 { Grouping::Paragraphs } else { Grouping::Lines };
        let objects = read("a page", || session.page_objects(entry.key, grouping))?;
        let details = read("a page", || session.page_details(entry.key))?;
        match random.next(6) {
            0 if !objects.texts.is_empty() => {
                let index = random.next(objects.texts.len());
                let text = &objects.texts[index];
                let char = |(i, &c)| EditChar { c, keep: Some(i), like: Some(i), face: None, size: None, color: None };
                let mut chars: Vec<EditChar> = text.chars.iter().enumerate().map(char).collect();
                let like = random.next(chars.len());
                chars.insert(like, EditChar { c: 'Ж', keep: None, ..chars[like].clone() });
                let target = TextTarget::Existing { key: entry.key, grouping, index };
                session.change_text(TextEdit { page: entry.id, target, chars, shape: text.shape });
            }
            1 => session.rotate_pages(vec![entry.id], 1),
            2 if pages.len() > 1 => session.delete_pages(vec![entry.id]),
            3 if !details.fields.is_empty() => {
                let field = &details.fields[random.next(details.fields.len())];
                session.fill_field(entry.id, field.index, FieldValue::Text("Проверка".into()));
                session.fill_field(entry.id, field.index, FieldValue::Toggle);
            }
            4 => {
                let rgba = Arc::new(vec![200; 16 * 16 * 4]);
                session.add_picture(entry.id, PictureSource::Pixels { width: 16, height: 16, rgba }, None);
            }
            _ => session.undo(),
        }
        settle(&session)?;
    }
    search.stop();
    let count = session.status().pages.len();
    let target = path.with_extension("saved.pdf");
    session.save_as(&target);
    settle(&session)?;
    let saved = session.status().path.as_deref() == Some(&target);
    let notices = session.take_notices();
    drop(session);
    if !saved {
        let reason = notices.iter().rev().find_map(|n| match n {
            Notice::Failed(Action::SaveAs, reason) => Some(reason.clone()),
            _ => None,
        });
        return reason.map(|r| format!("cannot be saved: {r}")).ok_or_else(|| "nothing is said about saving".into());
    }
    let document = Document::open(&target).map_err(|e| format!("the saved file does not open: {}", e.message))?;
    let pages = document.page_count().map_err(|e| format!("the saved file has no pages: {}", e.message))?;
    let repaired = document.info().is_ok_and(|i| i.was_repaired);
    drop(document);
    let _ = std::fs::remove_file(&target);
    match (pages == count, repaired) {
        (true, false) => Ok("saved".into()),
        (false, _) => Err(format!("the saved file has {pages} pages instead of {count}")),
        (_, true) => Err("the saved file is damaged".into()),
    }
}

fn main() {
    let (mut files, mut rounds, mut seed) = (Vec::new(), 10u64, 1u64);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--rounds" => rounds = args.next().unwrap().parse().unwrap(),
            "--seed" => seed = args.next().unwrap().parse().unwrap(),
            "--use" => {
                let (path, seed) = (PathBuf::from(args.next().unwrap()), args.next().unwrap().parse().unwrap());
                report(use_file(&path, seed));
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }
    let folder = std::env::temp_dir().join("kokodoc-damage");
    std::fs::create_dir_all(&folder).unwrap();
    run_all(&jobs(&files, rounds, seed), |job| {
        let mut random = Random(job.seed);
        let mut data = std::fs::read(&job.file).unwrap();
        let what = damage(&mut data, &mut random);
        let copy = folder.join(format!("{:016x}.pdf", job.seed));
        std::fs::write(&copy, &data).unwrap();
        let outcome = run_apart(&copy, job.seed, &[]);
        if outcome == "saved" || outcome.starts_with("asks") {
            let _ = std::fs::remove_file(&copy);
        } else {
            println!("{outcome}\n   {} ({what})\n   {}", job.file.display(), copy.display());
        }
        outcome
    });
}
