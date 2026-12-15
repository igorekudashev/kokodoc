//! How long page operations and saving take: `cargo run --release -p kokodoc-engine --example pages -- FILE...`
//!
//! Works on copies in `testdata/generated/edited`; with `--keep` the results stay there.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use kokodoc_engine::render::Renderer;
use kokodoc_engine::session::{Notice, Phase, Session, Status};

fn wait(session: &Session, ready: impl Fn(&Status) -> bool) {
    while !ready(&session.status()) {
        for notice in session.take_notices() {
            if matches!(notice, Notice::Failed(..)) {
                println!("  {notice:?}");
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
}

fn step(session: &Session, name: &str, start: impl FnOnce(), ready: impl Fn(&Status) -> bool) {
    let from = session.status().revision;
    let started = Instant::now();
    start();
    wait(session, |s| s.revision > from && s.busy.is_none() && ready(s));
    println!("  {name:<34} {:>9.1} ms", started.elapsed().as_secs_f64() * 1e3);
}

fn size(path: &Path) -> f64 {
    std::fs::metadata(path).map_or(0.0, |m| m.len() as f64 / 1048576.0)
}

fn main() {
    let renderer = Renderer::new(|| {});
    let out = Path::new("testdata/generated/edited");
    std::fs::create_dir_all(out).unwrap();
    let keep = std::env::args().any(|a| a == "--keep");
    for original in std::env::args().skip(1).filter(|a| a != "--keep").map(PathBuf::from) {
        let file = out.join("pages-work.pdf");
        std::fs::copy(&original, &file).unwrap();
        println!("{} ({:.1} MB)", original.display(), size(&file));
        let started = Instant::now();
        let session = Session::open(&file, &renderer, Arc::new(|| {}));
        wait(&session, |s| s.phase == Phase::Ready && s.pages.entries.iter().all(|e| e.measured));
        println!("  {:<34} {:>9.1} ms", "open and measure", started.elapsed().as_secs_f64() * 1e3);
        let ids: Vec<_> = session.status().pages.entries.iter().map(|e| e.id).collect();
        let count = ids.len();

        step(&session, "turn one page", || session.rotate_pages(vec![ids[0]], 1), |_| true);
        step(&session, "save that", || session.save(), |s| !s.modified);
        if count > 1 {
            step(
                &session,
                "move the last page to the front",
                || session.move_pages(vec![ids[count - 1]], Some(ids[0])),
                |_| true,
            );
            step(&session, "save that", || session.save(), |s| !s.modified);
            step(&session, "turn all pages", || session.rotate_pages(ids.clone(), 1), |_| true);
            step(&session, "undo", || session.undo(), |_| true);
            let odd = ids.iter().copied().step_by(2).collect();
            step(&session, "delete every second page", || session.delete_pages(odd), |s| s.pages.len() < count);
            step(&session, "undo", || session.undo(), |s| s.pages.len() == count);
        }
        let other = original.clone();
        step(
            &session,
            "insert the same file again",
            || session.insert_files(vec![other], Some(ids[count / 2])),
            |s| s.pages.len() == count * 2,
        );
        step(&session, "save that", || session.save(), |s| !s.modified);
        println!("    now {:.1} MB", size(&file));
        let copy = out.join("pages-copy.pdf");
        step(&session, "save as", || session.save_as(&copy), |s| s.path.as_deref() == Some(&copy));
        println!("    now {:.1} MB", size(&copy));
        let part = out.join("pages-part.pdf");
        let some = session.status().pages.entries.iter().step_by(10).map(|e| e.id).collect();
        let started = Instant::now();
        session.extract(some, &part);
        wait(&session, |s| s.busy.is_some() || part.exists());
        wait(&session, |s| s.busy.is_none());
        println!("  {:<34} {:>9.1} ms", "extract every tenth page", started.elapsed().as_secs_f64() * 1e3);
        println!("    {:.1} MB", size(&part));
        drop(session);
        std::thread::sleep(std::time::Duration::from_millis(300));
        for file in [file, copy, part].into_iter().filter(|_| !keep) {
            let _ = std::fs::remove_file(file);
        }
    }
    renderer.shutdown();
}
