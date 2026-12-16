//! Patch the original nodes. Keep bookmarks, fields, links, tracked changes,
//! relationships and extension markup outside the edited ranges byte for byte.
use super::{
    Book, EMU, Image, Paragraph, REL, Style, W, invalid,
    package::{Media, Package},
    read::{attr, child, xml},
};
use crate::{content::Align, opc};
use kokodoc_mupdf::Result;
use roxmltree::Node;
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    ops::Range,
    sync::Arc,
};
mod paragraphs;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\'', "&apos;").replace('"', "&quot;")
}
fn qname<'a>(n: Node<'a, 'a>) -> &'a str {
    let source = n.document().input_text();
    source[n.range().start + 1..n.range().end].split([' ', '>', '/', '\t', '\n', '\r']).next().unwrap()
}

#[derive(Default)]
struct Patches(Vec<(Range<usize>, String)>);
impl Patches {
    fn insert(&mut self, at: usize, text: String) {
        self.0.push((at..at, text));
    }
    fn put(&mut self, n: Node, text: String) {
        self.0.push((n.range(), text));
    }
    fn append(&mut self, n: Node, text: String) {
        if text.is_empty() {
            return;
        }
        let source = &n.document().input_text()[n.range()];
        if source.ends_with("/>") {
            let at = n.range().end - 2;
            self.0.push((at..at + 2, format!(">{text}</{}>", qname(n))));
        } else if let Some(i) = source.rfind("</") {
            self.insert(n.range().start + i, text);
        }
    }
    fn region(mut self, source: &str, range: Range<usize>) -> Result<String> {
        self.0.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::with_capacity(range.len() + 256);
        let mut cursor = range.start;
        for (r, body) in self.0 {
            out.push_str(source.get(cursor..r.start).ok_or_else(invalid)?);
            out.push_str(&body);
            cursor = r.end;
        }
        out.push_str(source.get(cursor..range.end).ok_or_else(invalid)?);
        Ok(out)
    }
    fn finish(self, source: &str) -> Result<Vec<u8>> {
        let out = self.region(source, 0..source.len())?;
        // Never install a malformed document, even for an unfamiliar XML extension.
        xml(&out)?;
        Ok(out.into_bytes())
    }
}

fn content(s: &str) -> String {
    let mut out = String::new();
    let mut start = 0;
    for (i, c) in s.char_indices().filter(|(_, c)| matches!(c, '\t' | '\n' | '\x0c')) {
        if start < i {
            write!(out, "<w:t xml:space=\"preserve\">{}</w:t>", escape(&s[start..i])).unwrap();
        }
        out.push_str(match c {
            '\t' => "<w:tab/>",
            '\x0c' => "<w:br w:type=\"page\"/>",
            _ => "<w:br/>",
        });
        start = i + 1;
    }
    if start < s.len() {
        write!(out, "<w:t xml:space=\"preserve\">{}</w:t>", escape(&s[start..])).unwrap();
    }
    out
}

fn properties(s: &Style) -> String {
    let look = s.look();
    let family = escape(&look.family);
    let [r, g, b] = s.color;
    let size = (s.size * 2.).round() as u32;
    let u = if s.underline { "single" } else { "none" };
    let highlight = super::styles::HIGHLIGHTS
        .iter()
        .find(|(_, color)| *color == s.highlight)
        .map_or_else(String::new, |(name, _)| format!("<w:highlight w:val='{name}'/>"));
    format!(
        "<w:rPr><w:rFonts w:ascii='{family}' w:hAnsi='{family}' w:cs='{family}'/><w:b w:val='{}'/><w:i w:val='{}'/><w:strike w:val='{}'/><w:color w:val='{r:02X}{g:02X}{b:02X}'/><w:sz w:val='{size}'/><w:szCs w:val='{size}'/>{highlight}<w:u w:val='{u}'/></w:rPr>",
        look.bold as u8, look.italic as u8, s.strike as u8
    )
}

fn styled(p: &Paragraph) -> String {
    let mut out = String::new();
    for r in &p.runs {
        write!(out, "<w:r>{}{}</w:r>", properties(&r.style), content(&p.text[r.bytes.clone()])).unwrap();
    }
    out
}

fn tw(v: f32) -> i32 {
    (v * 20.).round() as i32
}

fn format_changes(old: Option<&super::Format>, p: &Paragraph) -> Vec<(&'static str, String)> {
    let f = &p.format;
    let mut items = Vec::new();
    if old.is_some_and(|o| o.page_before != f.page_before) {
        items.push(("pageBreakBefore", format!("<w:pageBreakBefore w:val='{}'/>", f.page_before as u8)));
    }
    if let Some(frame) = f.frame
        && old.is_none_or(|o| o.frame != Some(frame))
    {
        items.push((
            "framePr",
            format!(
                "<w:framePr w:w='{}' w:wrap='none' w:hAnchor='page' w:vAnchor='page' w:x='{}' w:y='{}'/>",
                tw(frame.width),
                tw(frame.at.x),
                tw(frame.at.y)
            ),
        ));
    }
    if old.is_none() {
        items.push(("spacing", "<w:spacing w:before='0' w:after='0' w:line='240' w:lineRule='auto'/>".into()));
    }
    if old.is_none_or(|o| (o.left, o.right, o.first) != (f.left, f.right, f.first)) {
        let kind = if f.first < 0. { "hanging" } else { "firstLine" };
        items.push((
            "ind",
            format!("<w:ind w:left='{}' w:right='{}' w:{kind}='{}'/>", tw(f.left), tw(f.right), tw(f.first.abs())),
        ));
    }
    if old.is_none_or(|o| o.align != f.align) {
        let a = match f.align {
            Align::Left => "left",
            Align::Right => "right",
            Align::Center => "center",
            Align::Justify => "both",
        };
        items.push(("jc", format!("<w:jc w:val='{a}'/>")));
    }
    items
}

// The elements of w:pPr are ordered. Insert new properties before the next
// group rather than moving unknown Word extensions or the section break.
fn order(name: &str) -> usize {
    match name {
        "pStyle" | "keepNext" | "keepLines" | "pageBreakBefore" => 0,
        "framePr" => 1,
        "spacing" => 3,
        "ind" => 4,
        "contextualSpacing" | "mirrorIndents" | "suppressOverlap" => 5,
        "jc" => 6,
        "textDirection" | "textAlignment" | "textboxTightWrap" | "outlineLvl" | "divId" | "cnfStyle" | "rPr"
        | "sectPr" | "pPrChange" => 7,
        _ => 2,
    }
}

fn paragraph_props(patch: &mut Patches, n: Node, old: &Paragraph, p: &Paragraph) {
    let mut extra = String::new();
    let props = child(n, "pPr");
    for (kind, text) in format_changes(Some(&old.format), p) {
        if let Some(pr) = props {
            if let Some(original) = child(pr, kind) {
                patch.put(original, text);
                continue;
            }
            if let Some(next) = pr.children().find(|c| c.is_element() && order(c.tag_name().name()) > order(kind)) {
                patch.insert(next.range().start, text);
                continue;
            }
        }
        extra.push_str(&text)
    }
    if !extra.is_empty() {
        if let Some(pr) = props {
            patch.append(pr, extra);
        } else if let Some(first) = n.children().find(|v| v.is_element()) {
            patch.insert(first.range().start, format!("<w:pPr>{extra}</w:pPr>"));
        }
    }
}

fn text_changes(
    patch: &mut Patches,
    n: Node,
    old: &Paragraph,
    p: &Paragraph,
    inserted: Vec<(usize, String)>,
) -> Result<()> {
    paragraph_props(patch, n, old, p);
    let input = n.document().input_text();
    let mut original = old.runs.iter().peekable();
    let mut current = p.runs.iter().peekable();
    let mut drawings = inserted.into_iter().peekable();
    for c in n.descendants().filter(|c| c.is_element()) {
        let slot = c.range().start;
        let Some(prev) = original.next_if(|r| r.slot == slot) else { continue };
        let run = c.parent_element().ok_or_else(invalid)?;
        let name = qname(run);
        let pr = child(run, "rPr").map_or("", |r| &input[r.range()]);
        let mut out = String::new();
        let mut same = false;
        while let Some(r) = current.next_if(|r| r.slot == slot) {
            let mut start = r.bytes.start;
            while let Some((at, drawing)) = drawings.next_if(|(at, _)| *at < r.bytes.end) {
                let before = p.text.get(start..at).ok_or_else(invalid)?;
                if prev.style == r.style {
                    out.push_str(&content(before));
                } else if !before.is_empty() {
                    write!(out, "</{name}><w:r>{}{}</w:r><{name}>{pr}", properties(&r.style), content(before)).unwrap();
                }
                out.push_str(&drawing);
                start = at;
            }
            let s = &p.text[start..r.bytes.end];
            if prev.style == r.style {
                same = out.is_empty() && s == &old.text[prev.bytes.clone()];
                out.push_str(&content(s));
            } else {
                // A style applies to the whole w:r. Restore its original properties
                // immediately afterwards, including for fields and embedded drawings.
                same = false;
                write!(out, "</{name}><w:r>{}{}</w:r><{name}>{pr}", properties(&r.style), content(s)).unwrap();
            }
        }
        if !same {
            patch.put(c, out);
        }
    }
    if original.next().is_some() || current.next().is_some() || drawings.next().is_some() {
        return Err(invalid());
    }
    Ok(())
}

fn drawing(pic: &Image, id: &str) -> String {
    let m = pic.matrix;
    let (w, h) = (m.a.hypot(m.b), m.c.hypot(m.d));
    let (cx, cy) = ((w * EMU).round() as i64, (h * EMU).round() as i64);
    let center = m.apply(kokodoc_mupdf::Point::new(0.5, 0.5));
    let x = ((center.x - w * 0.5) * EMU).round() as i64;
    let y = ((center.y - h * 0.5) * EMU).round() as i64;
    let rot = (m.b.atan2(m.a).to_degrees() * 60000.).round() as i32;
    let num = pic.id;
    let behind = pic.behind as u8;
    let (start, wrap, end) = if pic.inline {
        ("<wp:inline>".into(), "", "</wp:inline>")
    } else {
        (
            format!(
                "<wp:anchor distT='0' distB='0' distL='0' distR='0' simplePos='0' relativeHeight='{num}' behindDoc='{behind}' locked='0' layoutInCell='1' allowOverlap='1'><wp:simplePos x='0' y='0'/><wp:positionH relativeFrom='page'><wp:posOffset>{x}</wp:posOffset></wp:positionH><wp:positionV relativeFrom='page'><wp:posOffset>{y}</wp:posOffset></wp:positionV>"
            ),
            "<wp:wrapNone/>",
            "</wp:anchor>",
        )
    };
    format!(
        "<w:drawing xmlns:wp='http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing' xmlns:a='http://schemas.openxmlformats.org/drawingml/2006/main' xmlns:pic='http://schemas.openxmlformats.org/drawingml/2006/picture' xmlns:r='{REL}'>{start}<wp:extent cx='{cx}' cy='{cy}'/>{wrap}<wp:docPr id='{num}' name='Picture {num}'/><a:graphic><a:graphicData uri='http://schemas.openxmlformats.org/drawingml/2006/picture'><pic:pic><pic:nvPicPr><pic:cNvPr id='{num}' name='Picture {num}'/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed='{}'/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm rot='{rot}'><a:off x='0' y='0'/><a:ext cx='{cx}' cy='{cy}'/></a:xfrm><a:prstGeom prst='rect'><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic>{end}</w:drawing>",
        escape(id)
    )
}

#[derive(Default)]
struct MediaChanges {
    files: HashMap<String, Vec<u8>>,
    rels: String,
    types: String,
    used: HashSet<String>,
    next: u32,
}

impl MediaChanges {
    fn render(&mut self, pkg: &Package, pic: &Image, old: Option<Node>) -> Result<String> {
        let id = match &pic.media {
            Media::Original(_) => {
                let blip = old.and_then(|n| n.descendants().find(|n| n.has_tag_name("blip"))).ok_or_else(invalid)?;
                attr(blip, "embed").ok_or_else(invalid)?.to_string()
            }
            Media::Added { data, extension } => {
                let (id, relative, name) = loop {
                    self.next += 1;
                    let id = format!("kokodoc{}", self.next);
                    let relative = format!("media/{id}.{extension}");
                    let name = opc::target(&pkg.main, &relative).ok_or_else(invalid)?;
                    if !pkg.contains(&name) && !self.used.contains(&id) {
                        break (id, relative, name);
                    }
                };
                let mime = if *extension == "jpg" { "jpeg" } else { extension };
                write!(self.rels,"<Relationship xmlns='http://schemas.openxmlformats.org/package/2006/relationships' Id='{id}' Type='{REL}/image' Target='{relative}'/>").unwrap();
                write!(self.types,"<Override xmlns='http://schemas.openxmlformats.org/package/2006/content-types' PartName='/{}' ContentType='image/{mime}'/>",escape(&name)).unwrap();
                self.files.insert(name, data.as_ref().clone());
                id
            }
        };
        Ok(drawing(pic, &id))
    }

    fn images(
        &mut self,
        patch: &mut Patches,
        pkg: &Package,
        n: Node,
        old: &Paragraph,
        p: &Paragraph,
    ) -> Result<Vec<(usize, String)>> {
        for pic in &old.images {
            let c = n
                .descendants()
                .find(|c| c.has_tag_name("drawing") && Some(c.range().start) == pic.slot)
                .ok_or_else(invalid)?;
            if let Some(new) = p.images.iter().find(|i| i.slot == pic.slot) {
                if new.matrix != pic.matrix || new.inline != pic.inline || matches!(new.media, Media::Added { .. }) {
                    patch.put(c, self.render(pkg, new, Some(c))?);
                }
            } else {
                patch.put(c, String::new());
            }
        }
        let mut extra = String::new();
        let mut inserted = Vec::new();
        for pic in p.images.iter().filter(|pic| pic.slot.is_none()) {
            let xml = self.render(pkg, pic, None)?;
            if let Some(at) = pic.insert_at.filter(|at| *at < p.text.len()) {
                inserted.push((at, xml));
            } else {
                write!(extra, "<w:r>{xml}</w:r>").unwrap();
            }
        }
        patch.append(n, extra);
        inserted.sort_by_key(|i| i.0);
        Ok(inserted)
    }
}

fn append(source: &str, body: String) -> Result<Vec<u8>> {
    let doc = xml(source)?;
    let mut p = Patches::default();
    p.append(doc.root_element(), body);
    p.finish(source)
}

pub(super) fn changes(pkg: &mut Package, book: &Book) -> Result<HashMap<String, Vec<u8>>> {
    let mut media = MediaChanges::default();
    let changed: HashMap<_, _> = book
        .original
        .iter()
        .zip(&book.current)
        .filter(|(a, b)| !Arc::ptr_eq(a, b))
        .filter_map(|(old, p)| Some((old.source.as_ref()?.start, (old, p))))
        .collect();
    let extras = &book.current[book.original.len()..];
    let stub = book.original[0].source.is_none();
    if changed.is_empty() && extras.is_empty() && (!stub || Arc::ptr_eq(&book.original[0], &book.current[0])) {
        return Ok(media.files);
    }
    let path = opc::rels_path(&pkg.main);
    let relationships = if pkg.contains(&path) {
        pkg.string(&path)?
    } else {
        "<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'/>".into()
    };
    for n in xml(&relationships)?.root_element().children() {
        if let Some(id) = attr(n, "Id") {
            media.used.insert(id.into());
        }
    }
    let doc = xml(&pkg.source)?;
    let root = doc.root_element();
    let body = child(root, "body").ok_or_else(invalid)?;
    let mut patch = Patches::default();
    if root.lookup_namespace_uri(Some("w")).is_none() {
        let at = root.range().start + 1 + qname(root).len();
        let ns = root.tag_name().namespace().unwrap_or(W);
        patch.insert(at, format!(" xmlns:w='{}'", escape(ns)));
    }
    let mut found = 0;
    let structural = paragraphs::groups(book);
    let mut originals = Vec::new();
    for n in body.descendants().filter(|n| n.has_tag_name("p")) {
        if let Some(span) = structural.get(&n.range().start) {
            originals.push(n);
            found += usize::from(changed.contains_key(&n.range().start));
            if originals.len() == span.len() {
                let xml = paragraphs::rebuild(book, pkg, &mut media, &originals, span.clone())?;
                patch.put(originals[0], xml);
                for &extra in &originals[1..] {
                    patch.put(extra, String::new());
                }
                originals.clear();
            }
            continue;
        }
        if let Some(&(old, p)) = changed.get(&n.range().start) {
            found += 1;
            let inserted = media.images(&mut patch, pkg, n, old, p)?;
            text_changes(&mut patch, n, old, p, inserted)?;
        }
    }
    if found != changed.len() || !originals.is_empty() {
        return Err(invalid());
    }
    let mut empty = String::new();
    if stub {
        for &id in book.order.parts(0) {
            let p = &book.current[id];
            let mut items = styled(p);
            for pic in &p.images {
                write!(items, "<w:r>{}</w:r>", media.render(pkg, pic, None)?).unwrap();
            }
            let props = format_changes(None, p).into_iter().map(|(_, s)| s).collect::<String>();
            write!(empty, "<w:p><w:pPr>{props}</w:pPr>{items}</w:p>").unwrap();
        }
    }
    for p in extras.iter().filter(|p| p.anchor.is_some()) {
        if p.text.is_empty() {
            continue;
        }
        let anchor =
            p.anchor.and_then(|i| book.current.get(i)).and_then(|p| book.original.get(p.owner)).ok_or_else(invalid)?;
        let props = format_changes(None, p).into_iter().map(|(_, s)| s).collect::<String>();
        let text = format!("<w:p><w:pPr>{props}</w:pPr>{}</w:p>", styled(p));
        if let Some(r) = &anchor.source {
            patch.insert(r.end, text)
        } else {
            empty += &text;
        }
    }
    if !empty.is_empty() {
        if let Some(pr) = child(body, "sectPr") {
            patch.insert(pr.range().start, empty)
        } else {
            patch.append(body, empty)
        }
    }
    drop(doc);
    media.files.insert(pkg.main.clone(), patch.finish(&pkg.source)?);
    if !media.rels.is_empty() {
        media.files.insert(path, append(&relationships, media.rels)?);
        let types = "[Content_Types].xml";
        let src = pkg.string(types)?;
        media.files.insert(types.into(), append(&src, media.types)?);
    }
    Ok(media.files)
}
