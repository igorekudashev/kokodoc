//! Parse only the document parts that contribute to the view. Keep the original
//! positions of text nodes and drawings so changes never flatten a whole paragraph.
use super::{
    Book, EMU, Image, Paragraph, invalid,
    layout::{Block, Cell, Paper, Section},
    package::{Links, Package},
    styles::{Fonts, Lists, Styles, rgb},
};
use kokodoc_mupdf::{Matrix, Result};
use roxmltree::{Document, Node, ParsingOptions};
use std::sync::Arc;

pub(super) fn xml(s: &str) -> Result<Document<'_>> {
    Document::parse_with_options(s, ParsingOptions { nodes_limit: 6_000_000, ..Default::default() })
        .map_err(|_| invalid())
}

pub(super) fn child<'a>(n: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    n.children().find(|c| c.has_tag_name(name))
}
pub(super) fn attr<'a>(n: Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name() == name).map(|a| a.value())
}
pub(super) fn value<'a>(n: Node<'a, 'a>, name: &str) -> Option<&'a str> {
    attr(child(n, name)?, "val")
}
pub(super) fn number(n: Node, name: &str, default: f32) -> f32 {
    attr(n, name).and_then(|s| s.parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(default)
}
pub(super) fn twips(n: Node, name: &str, default: f32) -> f32 {
    (number(n, name, default * 20.) / 20.).clamp(-30000., 30000.)
}
pub(super) fn on(n: Node) -> bool {
    !matches!(attr(n, "val"), Some("false" | "off" | "none" | "0"))
}

fn paper(props: Option<Node>) -> Paper {
    let mut p = Paper::default();
    if let Some(n) = props.and_then(|s| child(s, "pgSz")) {
        p.width = twips(n, "w", p.width).clamp(36., 14400.);
        p.height = twips(n, "h", p.height).clamp(36., 14400.);
    }
    if let Some(n) = props.and_then(|s| child(s, "pgMar")) {
        p.left = twips(n, "left", p.left).clamp(0., p.width);
        p.right = twips(n, "right", p.right).clamp(0., p.width);
        p.top = twips(n, "top", p.top).abs().min(p.height);
        p.bottom = twips(n, "bottom", p.bottom).abs().min(p.height);
        p.header = twips(n, "header", p.header);
        p.footer = twips(n, "footer", p.footer);
    }
    p
}

fn picture(n: Node, pkg: &Package, links: &Links, paper: Paper) -> Option<Image> {
    let inline = child(n, "inline").is_some();
    let place = child(n, "inline").or_else(|| child(n, "anchor"))?;
    let blip = n.descendants().find(|c| c.has_tag_name("blip"))?;
    let media = pkg.media(links.parts.get(attr(blip, "embed")?)?)?;
    let ext = child(place, "extent")?;
    let w = (number(ext, "cx", 0.) / EMU).clamp(0.1, 30000.);
    let h = (number(ext, "cy", 0.) / EMU).clamp(0.1, 30000.);
    let position = |name, margin, extent, span| {
        let Some(pos) = child(place, name) else { return 0. };
        let start = if attr(pos, "relativeFrom") == Some("page") { 0. } else { margin };
        if let Some(align) = child(pos, "align").and_then(|n| n.text()) {
            return match align {
                "center" => (span - extent) / 2.,
                "right" | "bottom" => span - start - extent,
                _ => start,
            };
        }
        let offset = child(pos, "posOffset").and_then(|v| v.text()?.parse::<i64>().ok()).unwrap_or(0);
        start + (offset as f32 / EMU).clamp(-30000., 30000.)
    };
    let x = position("positionH", paper.left, w, paper.width);
    let y = position("positionV", paper.top, h, paper.height);
    let rotation = n.descendants().find(|c| c.has_tag_name("xfrm")).map_or(0., |c| number(c, "rot", 0.) / 60000.);
    let (s, c) = rotation.to_radians().sin_cos();
    let matrix = Matrix::new(w * c, w * s, h * s, -h * c, x + (w - w * c - h * s) * 0.5, y + (h - w * s + h * c) * 0.5);
    let id = child(place, "docPr").and_then(|n| attr(n, "id")?.parse().ok()).unwrap_or(0);
    Some(Image {
        slot: Some(n.range().start),
        insert_at: None,
        id,
        media,
        inline,
        behind: matches!(attr(place, "behindDoc"), Some("1" | "true")),
        matrix,
    })
}

struct Reader<'a> {
    styles: Styles<'a>,
    lists: Lists,
    fonts: Fonts,
    paragraphs: Vec<Arc<Paragraph>>,
}

impl Reader<'_> {
    fn paragraph(
        &mut self,
        n: Node,
        pkg: &Package,
        links: &Links,
        paper: Paper,
        scope: usize,
        width: f32,
    ) -> Result<Paragraph> {
        let (mut format, spec) = self.styles.para(n);
        let label = self.lists.label(&mut format);
        let mut p = Paragraph {
            id: self.paragraphs.len(),
            owner: self.paragraphs.len(),
            chain: self.paragraphs.len(),
            next: self.styles.following(n, &format, &mut self.fonts)?,
            following: false,
            source: Some(n.range()),
            anchor: None,
            scope,
            format,
            label,
            base: self.fonts.get(&spec)?,
            text: String::new(),
            runs: Vec::new(),
            images: Vec::new(),
            width,
            rows: Vec::new(),
        };
        if let Some(previous) = self.paragraphs.last()
            && previous.scope == scope
            && let Some(sibling) = n.prev_siblings().skip(1).find(|s| s.is_element())
            && previous.source.as_ref() == Some(&sibling.range())
            && child(sibling, "pPr").and_then(|pr| child(pr, "sectPr")).is_none()
        {
            p.chain = previous.chain;
        }
        let namespace = n.tag_name().namespace();
        for r in n.descendants().filter(|r| r.has_tag_name("r") && r.tag_name().namespace() == namespace) {
            let mut link = None;
            let mut skip = false;
            for parent in r.ancestors().skip(1).take_while(|v| *v != n) {
                match parent.tag_name().name() {
                    "del" | "moveFrom" | "p" | "Fallback" | "drawing" | "pict" => skip = true,
                    "hyperlink" => {
                        link = if let Some(id) = attr(parent, "id") {
                            links.urls.get(id).cloned()
                        } else {
                            attr(parent, "anchor").map(|name| format!("#{name}").into())
                        };
                    }
                    _ => {}
                }
            }
            if skip {
                continue;
            }
            let style = if let Some(pr) = child(r, "rPr") {
                let spec = self.styles.run(pr, &spec);
                if spec.hidden {
                    continue;
                }
                self.fonts.get(&spec)?
            } else {
                p.base.clone()
            };
            for part in r.children().filter(|n| n.is_element()) {
                let s = match part.tag_name().name() {
                    "t" => part.text().unwrap_or(""),
                    "tab" | "ptab" => "\t",
                    "br" if attr(part, "type") == Some("page") => "\x0c",
                    "br" | "cr" => "\n",
                    "noBreakHyphen" => "\u{2011}",
                    "softHyphen" => "\u{ad}",
                    "drawing" => {
                        if let Some(pic) = picture(part, pkg, links, paper) {
                            p.images.push(pic);
                        }
                        continue;
                    }
                    _ => continue,
                };
                p.push(s, part.range().start, style.clone(), link.clone());
            }
        }
        p.measure();
        Ok(p)
    }

    fn header(
        &mut self,
        pkg: &mut Package,
        props: Option<Node>,
        name: &str,
        paper: Paper,
    ) -> Result<Vec<Arc<Paragraph>>> {
        let Some(n) = props.and_then(|s| {
            s.children().find(|c| c.has_tag_name(name) && attr(*c, "type").is_none_or(|t| t == "default"))
        }) else {
            return Ok(vec![]);
        };
        let Some(part) = attr(n, "id").and_then(|id| pkg.links.parts.get(id)).cloned() else { return Ok(vec![]) };
        let source = pkg.string(&part)?;
        let links = pkg.relationships(&part)?;
        let mut result = Vec::new();
        for node in xml(&source)?.descendants().filter(|n| n.has_tag_name("p")) {
            let mut p = self.paragraph(node, pkg, &links, paper, 0, paper.column())?;
            p.id = usize::MAX;
            result.push(Arc::new(p));
        }
        Ok(result)
    }

    fn table(&mut self, t: Node, pkg: &Package, s: &mut Section) -> Result<()> {
        let paper = s.paper;
        let grid: Vec<_> = child(t, "tblGrid")
            .into_iter()
            .flat_map(|g| g.children())
            .filter(|n| n.has_tag_name("gridCol"))
            .map(|n| twips(n, "w", 0.).max(0.))
            .collect();
        let full = grid.iter().sum::<f32>().max(1.);
        let scale = (paper.column() / full).min(1.);
        let border = child(t, "tblPr")
            .and_then(|n| child(n, "tblBorders"))
            .and_then(|n| child(n, "top"))
            .map_or(0xffa0a0a0, |n| if on(n) && attr(n, "val") != Some("nil") { 0xff404040 } else { 0 });
        for row in t.children().filter(|n| n.has_tag_name("tr")) {
            let mut cells = Vec::new();
            let count = row.children().filter(|n| n.has_tag_name("tc")).count().max(1);
            let mut col = 0;
            for tc in row.children().filter(|n| n.has_tag_name("tc")) {
                let props = child(tc, "tcPr");
                let span = props
                    .and_then(|s| value(s, "gridSpan"))
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(1usize)
                    .clamp(1, 1024);
                let mut width = grid.get(col..col + span).unwrap_or_default().iter().sum::<f32>() * scale;
                if width < 1. {
                    width = paper.column() / count as f32
                }
                let fill = props
                    .and_then(|s| child(s, "shd"))
                    .and_then(|n| rgb(attr(n, "fill")?))
                    .map_or(0, |[r, g, b]| u32::from_be_bytes([255, r, g, b]));
                let start = self.paragraphs.len();
                for n in tc
                    .descendants()
                    .filter(|n| n.has_tag_name("p") && !n.ancestors().any(|a| a.has_tag_name("drawing")))
                {
                    let p = self.paragraph(n, pkg, &pkg.links, paper, tc.range().start, (width - 10.).max(1.))?;
                    self.paragraphs.push(Arc::new(p));
                }
                cells.push(Cell { paragraphs: start..self.paragraphs.len(), width, fill });
                col += span;
            }
            let minimum = child(row, "trPr").and_then(|n| child(n, "trHeight")).map_or(0., |n| twips(n, "val", 0.));
            s.blocks.push(Block::Table { cells, minimum, border });
        }
        Ok(())
    }
}

fn blocks<'a>(n: Node<'a, 'a>, out: &mut Vec<Node<'a, 'a>>, depth: usize) {
    if depth > 64 {
        return;
    }
    for c in n.children().filter(|n| n.is_element()) {
        match c.tag_name().name() {
            "p" | "tbl" | "sectPr" => out.push(c),
            "sdt" | "sdtContent" | "customXml" | "ins" | "moveTo" => blocks(c, out, depth + 1),
            _ => {}
        }
    }
}

impl Book {
    pub(super) fn read(pkg: &mut Package) -> Result<Self> {
        let styles = pkg.related("styles", "word/styles.xml")?;
        let theme = pkg.related("theme", "word/theme/theme1.xml")?;
        let lists = pkg.related("numbering", "word/numbering.xml")?;
        let (styles, theme, lists) = (xml(&styles)?, xml(&theme)?, xml(&lists)?);
        let mut reader = Reader {
            styles: Styles::new(&styles, &theme),
            lists: Lists::new(&lists),
            fonts: Fonts::default(),
            paragraphs: Vec::new(),
        };
        let source = std::mem::take(&mut pkg.source);
        let doc = xml(&source)?;
        let root = doc.root_element();
        if !root.has_tag_name("document") {
            return Err(invalid());
        }
        let body = child(root, "body").ok_or_else(invalid)?;
        let mut nodes = Vec::new();
        blocks(body, &mut nodes, 0);
        let mut sections = Vec::new();
        let mut start = 0;
        for (i, &n) in nodes.iter().enumerate() {
            let props =
                if n.has_tag_name("sectPr") { Some(n) } else { child(n, "pPr").and_then(|p| child(p, "sectPr")) };
            if props.is_none() && i + 1 < nodes.len() {
                continue;
            }
            let paper = paper(props);
            let mut s = Section {
                paper,
                header: reader.header(pkg, props, "headerReference", paper)?,
                footer: reader.header(pkg, props, "footerReference", paper)?,
                blocks: Vec::new(),
            };
            for &b in &nodes[start..=i] {
                if b.has_tag_name("tbl") {
                    reader.table(b, pkg, &mut s)?;
                } else if b.has_tag_name("p") {
                    let p = reader.paragraph(b, pkg, &pkg.links, paper, 0, paper.column())?;
                    s.blocks.push(Block::Text(p.id));
                    reader.paragraphs.push(Arc::new(p));
                }
            }
            start = i + 1;
            sections.push(s);
        }
        if sections.is_empty() {
            sections.push(Section::default())
        }
        if reader.paragraphs.is_empty() {
            // A legal empty body still needs an anchor for pasted pictures and text.
            let stub = xml("<p/>")?;
            let paper = sections[0].paper;
            let mut p = reader.paragraph(stub.root_element(), pkg, &pkg.links, paper, 0, paper.column())?;
            p.source = None;
            reader.paragraphs.push(Arc::new(p));
            sections[0].blocks.push(Block::Text(0));
        }
        let mut bookmarks = std::collections::HashMap::<usize, Vec<String>>::new();
        let mut next_image = 1;
        for n in doc.descendants().filter(|n| n.is_element()) {
            if n.has_tag_name("docPr")
                && let Some(id) = attr(n, "id").and_then(|id| id.parse::<u32>().ok())
            {
                next_image = next_image.max(id.saturating_add(1));
            } else if n.has_tag_name("bookmarkStart")
                && let Some(name) = attr(n, "name")
            {
                let i =
                    reader.paragraphs.partition_point(|p| p.source.as_ref().is_some_and(|r| r.end <= n.range().start));
                bookmarks.entry(i).or_default().push(format!("#{name}"));
            }
        }
        drop(doc);
        pkg.source = source;
        Ok(Self {
            lists: reader.lists,
            order: Arc::new(super::flow::Order::new(reader.paragraphs.len())),
            current: reader.paragraphs.clone(),
            original: reader.paragraphs,
            bookmarks,
            sections,
            next_image,
            fonts: reader.fonts,
        })
    }
}
