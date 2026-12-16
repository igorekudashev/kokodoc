//! Structural edits only. Distribute the existing XML runs between their new
//! paragraphs. A hyperlink spanning a split gets a wrapper on each side, while
//! bookmarks, fields, comments and other opaque nodes are emitted just once.
use super::{
    Book, HashMap, MediaChanges, Node, Package, Paragraph, Patches, Range, Result, child, content, format_changes,
    invalid, paragraph_props, properties, qname,
};
use crate::docx::package::Media;

pub(super) fn groups(book: &Book) -> HashMap<usize, Range<usize>> {
    let mut groups = HashMap::new();
    let mut i = 0;
    while i < book.original.len() {
        let start = i;
        i += 1;
        while i < book.original.len() && book.order.parts(i).is_empty() {
            i += 1;
        }
        if i == start + 1
            && book.order.parts(start) == [start]
            && !book.current[start].following
            && !(book.original[start].runs.is_empty()
                && (!book.current[start].runs.is_empty() || book.original[start].format != book.current[start].format))
        {
            continue;
        }
        for p in &book.original[start..i] {
            if let Some(source) = &p.source {
                groups.insert(source.start, start..i);
            }
        }
    }
    groups
}

fn raw<'a>(n: Node<'a, '_>) -> &'a str {
    &n.document().input_text()[n.range()]
}

fn opening<'a>(n: Node<'a, '_>) -> &'a str {
    let text = raw(n);
    &text[..=text.find('>').unwrap()]
}

fn props(n: Node, old: &Paragraph, p: &Paragraph, section: Option<Node>) -> Result<String> {
    let mut edits = Patches::default();
    let sect = section.map_or("", raw);
    if p.following
        && let Some(next) = &p.next
    {
        let mut properties = String::new();
        if !next.name.is_empty() {
            properties = format!("<w:pStyle w:val='{}'/>", super::escape(&next.name));
        }
        for (_, xml) in format_changes(Some(&next.format), p) {
            properties += &xml;
        }
        return Ok(format!("<w:pPr>{properties}{sect}</w:pPr>"));
    }
    if let Some(pr) = child(n, "pPr") {
        paragraph_props(&mut edits, n, old, p);
        if let Some(previous) = child(pr, "sectPr") {
            edits.put(previous, sect.to_owned());
        } else if let Some(change) = child(pr, "pPrChange") {
            edits.insert(change.range().start, sect.to_owned());
        } else if raw(pr).ends_with("/>") && !sect.is_empty() {
            let xml = edits.region(n.document().input_text(), pr.range())?;
            if let Some(end) = xml.rfind("</") {
                return Ok(format!("{}{sect}{}", &xml[..end], &xml[end..]));
            }
            return Ok(format!("<w:pPr>{sect}</w:pPr>"));
        } else {
            edits.append(pr, sect.to_owned());
        }
        edits.region(n.document().input_text(), pr.range())
    } else {
        let extra = format_changes(Some(&old.format), p).into_iter().map(|(_, text)| text).collect::<String>();
        Ok(if extra.is_empty() && sect.is_empty() { String::new() } else { format!("<w:pPr>{extra}{sect}</w:pPr>") })
    }
}

type Pieces = Vec<(usize, String)>;

#[derive(Default)]
struct Slots {
    // An empty entry denotes deleted content. Missing entries are opaque XML.
    parts: HashMap<usize, Pieces>,
    current: usize,
}

impl Slots {
    fn take(&mut self, n: Node, depth: usize) -> Result<Pieces> {
        if depth > 64 {
            return Err(invalid());
        }
        if let Some(items) = self.parts.remove(&n.range().start) {
            if let Some((i, _)) = items.last() {
                self.current = *i;
            }
            return Ok(items);
        }
        // Do not descend into pictures, field data or other extension subtrees.
        if !n.is_element()
            || n.has_tag_name("drawing")
            || n.has_tag_name("pict")
            || !n.descendants().any(|c| self.parts.contains_key(&c.range().start))
        {
            return Ok(vec![(self.current, raw(n).to_owned())]);
        }
        let name = qname(n);
        let pr = if n.has_tag_name("r") { child(n, "rPr") } else { None };
        let prefix = pr.map_or("", raw);
        let mut result = Pieces::new();
        for c in n.children().filter(|c| Some(*c) != pr) {
            for (i, s) in self.take(c, depth + 1)? {
                if result.last().is_none_or(|(last, _)| *last != i) {
                    result.push((i, format!("{}{prefix}", opening(n))));
                }
                result.last_mut().unwrap().1 += &s;
            }
        }
        for (_, xml) in &mut result {
            *xml += &format!("</{name}>");
        }
        Ok(result)
    }
}

pub(super) fn rebuild(
    book: &Book,
    pkg: &Package,
    media: &mut MediaChanges,
    nodes: &[Node],
    span: Range<usize>,
) -> Result<String> {
    let ids = book.order.parts(span.start);
    let mut slots = Slots::default();
    let mut old_runs = HashMap::new();
    let mut old_pics = HashMap::new();
    let mut elements = HashMap::new();
    for (node, p) in nodes.iter().zip(&book.original[span.clone()]) {
        for r in &p.runs {
            old_runs.insert(r.slot, (r, &p.base));
            slots.parts.insert(r.slot, vec![]);
        }
        for pic in &p.images {
            let slot = pic.slot.ok_or_else(invalid)?;
            old_pics.insert(slot, pic);
            slots.parts.insert(slot, vec![]);
        }
        for n in node.descendants().filter(|n| n.is_element()) {
            if slots.parts.contains_key(&n.range().start) {
                elements.insert(n.range().start, n);
            }
        }
    }
    let mut bodies = vec![String::new(); ids.len()];
    let mut after = vec![String::new(); ids.len()];
    for (i, &id) in ids.iter().enumerate() {
        let p = &book.current[id];
        let mut inserted = Vec::new();
        for pic in &p.images {
            if let Some(slot) = pic.slot {
                let old = old_pics.get(&slot).ok_or_else(invalid)?;
                let n = *elements.get(&slot).ok_or_else(invalid)?;
                let data = if old.matrix == pic.matrix
                    && old.inline == pic.inline
                    && matches!(pic.media, Media::Original(_))
                {
                    raw(n).to_owned()
                } else {
                    media.render(pkg, pic, Some(n))?
                };
                slots.parts.get_mut(&slot).unwrap().push((i, data));
            } else {
                inserted.push((pic.position(p), media.render(pkg, pic, None)?));
            }
        }
        inserted.sort_by_key(|v| v.0);
        let mut inserted = inserted.into_iter().peekable();
        for run in &p.runs {
            let mut start = run.bytes.start;
            let mut data = String::new();
            while let Some((at, drawing)) = inserted.next_if(|(at, _)| *at < run.bytes.end) {
                data += &content(p.text.get(start..at).ok_or_else(invalid)?);
                data += &drawing;
                start = at;
            }
            data += &content(&p.text[start..run.bytes.end]);
            if let Some(&(old, base)) = old_runs.get(&run.slot) {
                // In a join the original run might inherit a different paragraph
                // style. Make its resolved formatting explicit in that case.
                if run.style != old.style || base != &p.base {
                    let r = elements.get(&run.slot).and_then(|n| n.parent_element()).ok_or_else(invalid)?;
                    let pr = child(r, "rPr").map_or("", raw);
                    data = format!("</{}><w:r>{}{data}</w:r>{}{pr}", qname(r), properties(&run.style), opening(r));
                }
            } else {
                // In a previously blank paragraph the virtual slot precedes its children.
                data = format!("<w:r>{}{data}</w:r>", properties(&run.style));
            }
            slots.parts.entry(run.slot).or_default().push((i, data));
        }
        for (_, drawing) in inserted {
            after[i] += &format!("<w:r>{drawing}</w:r>");
        }
    }
    for &n in nodes {
        if let Some(items) = slots.parts.remove(&n.range().start) {
            for (i, text) in items {
                bodies[i] += &text;
                slots.current = i;
            }
        }
        for c in n.children().filter(|n| !n.has_tag_name("pPr")) {
            for (i, text) in slots.take(c, 0)? {
                bodies[i] += &text;
            }
        }
    }
    if slots.parts.values().any(|v| !v.is_empty()) {
        return Err(invalid());
    }
    let mut out = String::new();
    let source = nodes[0];
    let section = child(*nodes.last().unwrap(), "pPr").and_then(|n| child(n, "sectPr"));
    for (i, &id) in ids.iter().enumerate() {
        let p = &book.current[id];
        let section = section.filter(|_| i + 1 == ids.len());
        let properties = props(source, &book.original[span.start], p, section)?;
        if i == 0 && !raw(source).ends_with("/>") {
            out += opening(source)
        } else {
            out += "<w:p>";
        }
        out += &properties;
        out += &bodies[i];
        out += &after[i];
        if i == 0 && !raw(source).ends_with("/>") {
            out += &format!("</{}>", qname(source))
        } else {
            out += "</w:p>";
        }
    }
    Ok(out)
}
