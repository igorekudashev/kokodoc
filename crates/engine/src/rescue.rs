//! Finding the pages of damaged documents.
//!
//! When a file is cut off or overwritten, the list of its pages is often lost while many pages are still there:
//! most programs write the list at the very end. Then a new list is made of everything that looks like a page.

use std::collections::HashSet;

use kokodoc_mupdf::{Document, Error, Obj, Result};

use crate::edits::A4;

/// Whether the list of pages is in order: every page is there once, and as many as the document promises.
pub(crate) fn is_complete(doc: &Document) -> bool {
    let (mut seen, mut pages) = (HashSet::new(), Vec::new());
    if let Some(list) = old_list(doc) {
        walk(&list, 0, &mut seen, &mut pages);
    }
    let same = |(i, page): (usize, &Obj)| doc.page_object(i).is_ok_and(|found| found.number() == page.number());
    !pages.is_empty() && doc.page_count().is_ok_and(|n| n == pages.len()) && pages.iter().enumerate().all(same)
}

fn old_list(doc: &Document) -> Option<Obj<'_>> {
    doc.trailer().ok()?.get("Root")?.get("Pages")
}

fn is_page(object: &Obj) -> bool {
    match object.get("Type").and_then(|t| t.as_name()) {
        Some(kind) => kind == "Page",
        None => object.get("MediaBox").is_some() && object.get("Kids").is_none() && object.get("Contents").is_some(),
    }
}

/// Collects the pages below a node of the old list.
fn walk<'d>(node: &Obj<'d>, depth: usize, seen: &mut HashSet<i32>, pages: &mut Vec<Obj<'d>>) {
    let Some(number) = node.number() else { return };
    if depth > 64 || !node.is_dict() || !seen.insert(number) {
        return;
    }
    match node.get("Kids") {
        Some(kids) => kids.items().iter().for_each(|kid| walk(kid, depth + 1, seen, pages)),
        None if is_page(node) => pages.push(node.clone()),
        None => {}
    }
}

/// Gives the document a new list with all pages that can be found. The document must not have a history yet.
pub(crate) fn rescue_pages(doc: &Document) -> Result<()> {
    let (mut seen, mut pages) = (HashSet::new(), Vec::new());
    if let Some(list) = old_list(doc) {
        walk(&list, 0, &mut seen, &mut pages);
    }
    // Pieces of the list that nobody refers to any more, then single pages: both in the order of the file.
    let objects = || (1..doc.info().map_or(0, |i| i.object_count as i32)).filter_map(|n| doc.object(n).ok());
    for piece in objects().filter(|o| o.get("Kids").is_some() && o.get("Type").is_some_and(|t| t.is_name("Pages"))) {
        if piece.get("Parent").is_none_or(|p| !p.is_dict()) {
            walk(&piece, 0, &mut seen, &mut pages);
        }
    }
    for page in objects().filter(is_page) {
        walk(&page, 0, &mut seen, &mut pages);
    }
    if pages.is_empty() {
        return Err(Error::new("the document has no pages"));
    }

    let kids = doc.new_array()?;
    let list = doc.new_dict()?;
    list.set("Type", &doc.new_name("Pages")?)?;
    list.set("Count", &doc.new_int(pages.len() as i64)?)?;
    let list = doc.add_object(&list)?;
    for page in &pages {
        // What pages inherit from the old list would be lost with it.
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if page.get(key).is_none()
                && let Some(value) = page.get_inheritable(key)
            {
                let is_shared = value.number().is_some() || !(value.is_dict() || value.is_array());
                page.set(key, &if is_shared { value } else { value.copy()? })?;
            }
        }
        if page.get("MediaBox").and_then(|b| b.as_rect()).is_none_or(|b| b.is_empty()) {
            let sheet = doc.new_array()?;
            [0.0, 0.0, A4[0], A4[1]].iter().try_for_each(|v| sheet.push(&doc.new_real(*v)?))?;
            page.set("MediaBox", &sheet)?;
        }
        page.set("Type", &doc.new_name("Page")?)?;
        page.set("Parent", &list)?;
        kids.push(page)?;
    }
    list.set("Kids", &kids)?;
    let root = match doc.trailer()?.get("Root").filter(Obj::is_dict) {
        Some(root) => root,
        None => {
            let root = doc.new_dict()?;
            root.set("Type", &doc.new_name("Catalog")?)?;
            let root = doc.add_object(&root)?;
            // Asked for anew: the first object that is added to a document gives it another trailer.
            doc.trailer()?.set("Root", &root)?;
            root
        }
    };
    root.set("Pages", &list)?;
    if is_complete(doc) { Ok(()) } else { Err(Error::new("the document has no pages")) }
}
