//! Prints a file without paper: `print FILE OUTPUT [--printer NAME] [--pages N] [--scaling fit|actual|shrink]`.
//!
//! The output is what the printer would get; with "Microsoft Print to PDF", the default, it is a PDF file.
//! Without arguments the installed printers are listed.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kokodoc_engine::print::{PrintJob, Scaling};
use kokodoc_engine::printer::printers;
use kokodoc_engine::render::Renderer;
use kokodoc_engine::session::{Notice, Phase, Session};

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut files, mut printer) = (Vec::new(), "Microsoft Print to PDF".to_owned());
    let (mut count, mut scaling) = (usize::MAX, Scaling::Shrink);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--printer" => printer = args.next().unwrap(),
            "--pages" => count = args.next().unwrap().parse().unwrap(),
            "--scaling" => {
                scaling = match args.next().unwrap().as_str() {
                    "fit" => Scaling::Fit,
                    "actual" => Scaling::Actual,
                    _ => Scaling::Shrink,
                }
            }
            _ => files.push(std::path::absolute(arg).unwrap()),
        }
    }
    let [file, output] = &files[..] else { return println!("{:?}", printers()) };
    let renderer = Renderer::new(|| {});
    let session = Session::open(file, &renderer, Arc::new(|| {}));
    while session.status().phase == Phase::Opening {
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    let pages: Vec<_> = session.status().pages.entries.iter().take(count).map(|e| e.id).collect();
    let output_file = Some(output.clone());
    session.print(PrintJob { printer, setup: None, pages, copies: 1, collate: true, scaling, output: output_file });
    let notice = loop {
        if let Some(notice) = session.take_notices().pop() {
            break notice;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    match notice {
        Notice::Printed(n) => println!("{n} pages in {:.2} s: {}", start.elapsed().as_secs_f64(), output.display()),
        other => println!("{other:?}"),
    }
}
