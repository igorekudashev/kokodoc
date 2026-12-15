//! Measures the basic steps of showing a page: `bench FILE [PAGE]`.
//!
//! Every number is the best of several runs on one thread; the program itself uses many.

use std::time::Instant;

use kokodoc_engine::content::{find_lines, read_page};
use kokodoc_mupdf::{DisplayList, Document, Matrix};

fn best<T>(runs: usize, mut f: impl FnMut() -> T) -> (f64, T) {
    let mut best = f64::INFINITY;
    let mut result = None;
    for _ in 0..runs {
        let start = Instant::now();
        result = Some(f());
        best = best.min(start.elapsed().as_secs_f64() * 1e3);
    }
    (best, result.unwrap())
}

fn render(list: &DisplayList, scale: f32, x: i32, y: i32, w: usize, h: usize) {
    let mut rgba = vec![0u8; w * h * 4];
    list.render(&Matrix::scale(scale, scale), x, y, w, h, &mut rgba, None).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let page = args.get(2).map_or(0, |p| p.parse::<usize>().unwrap() - 1);
    let (ms, doc) = best(3, || Document::open(args[1].as_ref()).unwrap());
    println!("open                     {ms:8.2} ms");
    let (ms, count) = best(1, || doc.page_count().unwrap());
    println!("count pages ({count:>7})    {ms:8.2} ms");
    let (ms, infos) = best(1, || doc.page_infos(0, count).unwrap());
    println!("measure all pages        {ms:8.2} ms");
    let info = infos[page];
    let (ms, list) = best(3, || doc.page_list(page, 3, None).unwrap());
    println!("interpret page {:<6}    {ms:8.2} ms   {:?}", page + 1, list.stats());
    for (name, scale) in [("thumbnail", 116.0 / info.width), ("at 132 %", 1.764), ("at 400 %", 5.33)] {
        let (w, h) = ((info.width * scale) as usize, (info.height * scale) as usize);
        if w * h < 40_000_000 {
            kokodoc_mupdf::shrink_store(0);
            let (first, _) = best(1, || render(&list, scale, 0, 0, w, h));
            let (again, _) = best(3, || render(&list, scale, 0, 0, w, h));
            println!("whole page {name:<12}  {first:8.2} ms   again {again:.2} ms   {w}x{h}");
        }
        if w > 800 && h > 800 {
            let (ms, _) = best(3, || render(&list, scale, w as i32 / 2 - 192, h as i32 / 2 - 192, 384, 384));
            println!("tile 384   {name:<12}  {ms:8.2} ms");
        }
    }
    // The same tiles drawn by a growing number of threads: shows how much they disturb each other.
    let (w, h) = ((info.width * 3.7) as i32, (info.height * 3.7) as i32);
    for threads in [1, 2, 4, 8, 12] {
        let next = std::sync::atomic::AtomicI32::new(0);
        let work = || loop {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if i >= 48 {
                break;
            }
            render(&list, 3.7, (i % 8) * w / 9, (i / 8) * h / 7, 384, 384);
        };
        let (ms, ()) = best(2, || {
            next.store(0, std::sync::atomic::Ordering::Relaxed);
            std::thread::scope(|s| (0..threads).for_each(|_| drop(s.spawn(work))));
        });
        println!("48 tiles, {threads:>2} threads     {ms:8.2} ms");
    }
    let (ms, text) = best(3, || doc.page_text(page, None).unwrap());
    println!("extract text             {ms:8.2} ms   {} characters", text.chars.len());
    let (ms, model) = best(3, || read_page(&doc, page).unwrap());
    println!("read for editing         {ms:8.2} ms   {} glyphs, {} images", model.glyphs.len(), model.images.len());
    let (ms, lines) = best(3, || find_lines(&model));
    println!("find lines               {ms:8.2} ms   {} lines", lines.len());
}
