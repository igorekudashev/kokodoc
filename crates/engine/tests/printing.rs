//! Printing, with the printer of Windows that writes PDF files. Skipped where it is not installed.

mod common;

use std::time::{Duration, Instant};

use common::{Opened, book, temp};
use kokodoc_engine::pdf::{Document, Matrix};
use kokodoc_engine::print::{PrintJob, Scaling};
use kokodoc_engine::printer::printers;
use kokodoc_engine::session::Notice;

const PRINTER: &str = "Microsoft Print to PDF";

#[test]
fn changed_pages_are_printed() {
    if !printers().names.iter().any(|n| n == PRINTER) {
        return eprintln!("{PRINTER} is not installed");
    }
    let (path, output) = (temp("print.pdf"), temp("printed.pdf"));
    let _ = std::fs::remove_file(&output);
    book(&path, 5, None);
    let doc = Opened::file(&path);
    // Nothing of this is in the file yet.
    doc.session.delete_pages(vec![doc.ids()[0]]);
    doc.session.rotate_pages(vec![doc.ids()[2]], 1);
    doc.wait("changes", |s| s.pages.len() == 4);
    let pages = doc.ids()[1..3].to_vec();
    let (printer, output_file) = (PRINTER.to_owned(), Some(output.clone()));
    let scaling = Scaling::Fit;
    doc.session.print(PrintJob {
        printer,
        setup: None,
        pages,
        copies: 2,
        collate: false,
        scaling,
        output: output_file,
    });
    doc.wait("the beginning", |s| s.printing.is_some());
    // The document can be changed while it is being printed.
    doc.session.delete_pages(vec![doc.ids()[1]]);
    doc.wait("another change", |s| s.pages.len() == 3);
    doc.wait("the end", |s| s.printing.is_none());
    let notices = doc.settle();
    assert!(matches!(notices[..], [Notice::Printed(2)]), "{notices:?}");

    // The file is completed by another program after the job has ended.
    let start = Instant::now();
    let printed = loop {
        match Document::open(&output) {
            Ok(d) if !d.info().unwrap().was_repaired => break d,
            _ => assert!(start.elapsed() < Duration::from_secs(30), "the printed file is not complete"),
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(printed.page_count().unwrap(), 4, "two copies of two pages");
    for page in 0..4 {
        let list = printed.page_list(page, 0, None).unwrap();
        let mut rgba = vec![0; 300 * 420 * 4];
        list.render(&Matrix::scale(0.5, 0.5), 0, 0, 300, 420, &mut rgba, None).unwrap();
        assert!(rgba.chunks(4).any(|p| p[0] < 128), "page {page} is empty");
    }
}
