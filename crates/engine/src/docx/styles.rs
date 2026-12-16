//! Resolve inherited paragraph and character properties before measuring any text.
use super::{
    Font, Format, Frame, Style, invalid,
    read::{attr, child, number, on, twips, value},
};
use crate::content::{Align, fonts::face_id};
use kokodoc_mupdf::{FontFile, Point, Result, sysfont::system_fonts};
use roxmltree::{Document, Node};
use std::{collections::HashMap, sync::Arc};

pub(super) const HIGHLIGHTS: &[(&str, u32)] = &[
    ("yellow", 0xffffff00),
    ("green", 0xff00ff00),
    ("cyan", 0xff00ffff),
    ("magenta", 0xffff00ff),
    ("red", 0xffff0000),
    ("blue", 0xff0000ff),
    ("lightGray", 0xffc0c0c0),
    ("darkGray", 0xff808080),
    ("black", 0xff000000),
    ("white", 0xffffffff),
    ("darkBlue", 0xff000080),
    ("darkCyan", 0xff008080),
    ("darkGreen", 0xff008000),
    ("darkMagenta", 0xff800080),
    ("darkRed", 0xff800000),
    ("darkYellow", 0xff808000),
];

#[derive(Default)]
pub(super) struct Fonts {
    names: HashMap<(String, bool, bool), usize>,
    files: HashMap<usize, Arc<Font>>,
}

impl Fonts {
    pub fn file(&mut self, id: usize) -> Result<Arc<Font>> {
        if let Some(f) = self.files.get(&id) {
            return Ok(f.clone());
        }
        let face = system_fonts().faces().get(id).ok_or_else(invalid)?;
        let file = FontFile::open(&face.path, face.index)?;
        let common = (0..0x500).map(|i| file.glyph(char::from_u32(i).unwrap()).unwrap_or((0, 0.55))).collect();
        let f = Arc::new(Font { file, id, common });
        self.files.insert(id, f.clone());
        Ok(f)
    }

    pub fn get(&mut self, spec: &Spec) -> Result<Style> {
        let key = (spec.name.clone(), spec.bold, spec.italic);
        let id = if let Some(id) = self.names.get(&key) {
            *id
        } else {
            let fonts = system_fonts();
            let f = fonts
                .find_in_family(&spec.name, spec.bold, spec.italic)
                .or_else(|| fonts.find(&spec.name, spec.bold, spec.italic))
                .or_else(|| fonts.find_in_family("Calibri", spec.bold, spec.italic))
                .or_else(|| fonts.find_similar(false, false, spec.bold, spec.italic))
                .ok_or_else(invalid)?;
            let id = face_id(f);
            self.names.insert(key, id);
            id
        };
        Ok(Style {
            font: self.file(id)?,
            size: spec.size,
            color: spec.color,
            underline: spec.underline,
            strike: spec.strike,
            highlight: spec.highlight,
        })
    }
}

#[derive(Clone)]
pub(super) struct Spec {
    name: String,
    size: f32,
    color: [u8; 3],
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    highlight: u32,
    pub hidden: bool,
}
impl Default for Spec {
    fn default() -> Self {
        Self {
            name: "Calibri".into(),
            size: 11.,
            color: [0; 3],
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            highlight: 0,
            hidden: false,
        }
    }
}

pub(super) fn rgb(s: &str) -> Option<[u8; 3]> {
    if s.len() != 6 {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(s, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

pub(super) struct Styles<'a> {
    base: (Format, Spec),
    rules: HashMap<&'a str, Node<'a, 'a>>,
    major: &'a str,
    minor: &'a str,
}

impl<'a> Styles<'a> {
    pub fn new(doc: &'a Document, theme: &'a Document) -> Self {
        let family = |name| {
            theme
                .descendants()
                .find(|n| n.has_tag_name(name))
                .and_then(|n| child(n, "latin"))
                .and_then(|n| attr(n, "typeface"))
                .filter(|s| !s.is_empty())
                .unwrap_or("Calibri")
        };
        let mut s = Self {
            base: Default::default(),
            rules: HashMap::new(),
            major: family("majorFont"),
            minor: family("minorFont"),
        };
        let mut default = None;
        for style in doc.root_element().children().filter(|n| n.has_tag_name("style")) {
            if let Some(id) = attr(style, "styleId") {
                s.rules.insert(id, style);
                if attr(style, "type") == Some("paragraph") && attr(style, "default") == Some("1") {
                    default = Some(id);
                }
            }
        }
        let mut f = Format::default();
        let mut r = Spec::default();
        if let Some(d) = child(doc.root_element(), "docDefaults") {
            if let Some(p) = child(d, "pPrDefault").and_then(|v| child(v, "pPr")) {
                paragraph(p, &mut f);
            }
            if let Some(p) = child(d, "rPrDefault").and_then(|v| child(v, "rPr")) {
                s.apply(p, &mut r);
            }
        }
        s.chain(default.or(Some("Normal")), &mut f, &mut r);
        s.base = (f, r);
        s
    }

    fn chain(&self, id: Option<&str>, f: &mut Format, r: &mut Spec) {
        let mut path = Vec::new();
        let mut next = id.and_then(|id| self.rules.get(id));
        while let Some(&n) = next {
            if path.len() == 32 || path.contains(&n) {
                break;
            }
            path.push(n);
            next = value(n, "basedOn").and_then(|id| self.rules.get(id));
        }
        for n in path.into_iter().rev() {
            if let Some(p) = child(n, "pPr") {
                paragraph(p, f);
            }
            if let Some(p) = child(n, "rPr") {
                self.apply(p, r);
            }
        }
    }

    pub fn para(&self, n: Node) -> (Format, Spec) {
        let (mut f, mut r) = self.base.clone();
        if let Some(p) = child(n, "pPr") {
            let id = value(p, "pStyle");
            self.chain(id, &mut f, &mut r);
            if f.heading.is_none()
                && let Some(s) = id.and_then(|name| name.strip_prefix("Heading"))
            {
                f.heading = s.parse::<usize>().ok().filter(|i| (1..=9).contains(i)).map(|i| i - 1);
            }
            paragraph(p, &mut f);
        }
        (f, r)
    }

    pub fn following(&self, n: Node, f: &Format, fonts: &mut Fonts) -> Result<Option<Arc<super::Following>>> {
        let id = child(n, "pPr").and_then(|p| value(p, "pStyle"));
        let next = id.and_then(|id| self.rules.get(id)).and_then(|n| value(*n, "next"));
        if next.is_none() && f.heading.is_none() && f.list.is_none() || next.is_some() && next == id && f.list.is_none()
        {
            return Ok(None);
        }
        let (mut format, mut spec) = self.base.clone();
        let name = next.filter(|_| f.list.is_none()).unwrap_or("");
        self.chain(Some(name), &mut format, &mut spec);
        Ok(Some(Arc::new(super::Following { name: name.to_owned(), format, base: fonts.get(&spec)? })))
    }

    pub fn run(&self, p: Node, base: &Spec) -> Spec {
        let mut r = base.clone();
        self.chain(value(p, "rStyle"), &mut Format::default(), &mut r);
        self.apply(p, &mut r);
        r
    }

    fn apply(&self, p: Node, r: &mut Spec) {
        for n in p.children().filter(|c| c.is_element()) {
            let v = attr(n, "val").unwrap_or("");
            match n.tag_name().name() {
                "rFonts" => {
                    let theme = attr(n, "asciiTheme").or_else(|| attr(n, "hAnsiTheme"));
                    if let Some(name) = attr(n, "ascii")
                        .or_else(|| attr(n, "hAnsi"))
                        .or_else(|| theme.map(|s| if s.starts_with("major") { self.major } else { self.minor }))
                    {
                        r.name = name.into();
                    }
                }
                "sz" => r.size = (number(n, "val", 22.) * 0.5).clamp(1., 500.),
                "color" => r.color = rgb(v).unwrap_or_default(),
                "b" => r.bold = on(n),
                "i" => r.italic = on(n),
                "u" => r.underline = on(n),
                "strike" | "dstrike" => r.strike = on(n),
                "vanish" => r.hidden = on(n),
                "highlight" => {
                    r.highlight = HIGHLIGHTS.iter().find(|(name, _)| *name == v).map_or(0, |h| h.1);
                }
                _ => {}
            }
        }
    }
}

fn paragraph(p: Node, f: &mut Format) {
    for n in p.children().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "jc" => {
                f.align = match attr(n, "val") {
                    Some("center") => Align::Center,
                    Some("right" | "end") => Align::Right,
                    Some("both" | "distribute") => Align::Justify,
                    _ => Align::Left,
                }
            }
            "spacing" => {
                f.before = twips(n, "before", f.before).max(0.);
                f.after = twips(n, "after", f.after).max(0.);
                if attr(n, "line").is_some() {
                    f.spacing = match attr(n, "lineRule") {
                        Some("exact" | "atLeast") => twips(n, "line", 12.).clamp(1., 2000.),
                        _ => -(number(n, "line", 240.) / 240.).clamp(0.2, 10.),
                    }
                }
            }
            "ind" => {
                f.left = twips(n, "left", twips(n, "start", f.left));
                f.right = twips(n, "right", twips(n, "end", f.right));
                f.first = twips(n, "firstLine", -twips(n, "hanging", -f.first));
            }
            "pageBreakBefore" => f.page_before = on(n),
            "outlineLvl" => f.heading = attr(n, "val").and_then(|s| s.parse().ok()).filter(|i| *i < 9),
            "numPr" => {
                let id = value(n, "numId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let level = value(n, "ilvl").and_then(|s| s.parse().ok()).unwrap_or(0usize).min(8);
                f.list = (id != 0).then_some((id, level));
            }
            "framePr" if attr(n, "x").is_some() && attr(n, "y").is_some() => {
                f.frame = Some(Frame {
                    at: Point::new(twips(n, "x", 0.), twips(n, "y", 0.)),
                    width: twips(n, "w", 240.).max(1.),
                });
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub(super) struct Lists {
    definitions: HashMap<(String, usize), (String, String, u32)>,
    ids: HashMap<u32, String>,
    counters: HashMap<u32, [u32; 9]>,
}
impl Lists {
    pub fn new(doc: &Document) -> Self {
        let mut lists = Self::default();
        for n in doc.root_element().children().filter(|n| n.is_element()) {
            if let Some(id) = attr(n, "abstractNumId") {
                for level in n.children().filter(|n| n.has_tag_name("lvl")) {
                    let i = attr(level, "ilvl").and_then(|s| s.parse().ok()).unwrap_or(0);
                    lists.definitions.insert(
                        (id.into(), i),
                        (
                            value(level, "numFmt").unwrap_or("bullet").into(),
                            value(level, "lvlText").unwrap_or("•").into(),
                            value(level, "start").and_then(|s| s.parse().ok()).unwrap_or(1),
                        ),
                    );
                }
            } else if let Some(id) = attr(n, "numId").and_then(|s| s.parse().ok())
                && let Some(t) = value(n, "abstractNumId")
            {
                lists.ids.insert(id, t.into());
            }
        }
        lists
    }

    pub fn renumber(&mut self, order: &[usize], current: &mut [Arc<super::Paragraph>]) {
        if self.ids.is_empty() {
            return;
        }
        self.counters.clear();
        for &id in order {
            let p = &mut current[id];
            if p.format.list.is_none() {
                continue;
            }
            let label = self.label(&mut p.format.clone());
            if label != p.label {
                Arc::make_mut(p).label = label;
            }
        }
    }

    pub fn label(&mut self, f: &mut Format) -> String {
        let Some((id, i)) = f.list else { return String::new() };
        if f.left == 0. {
            f.left = 36. * (i + 1) as f32;
        }
        f.first = 0.;
        let Some(def) = self.ids.get(&id).and_then(|s| self.definitions.get(&(s.clone(), i))) else {
            return "•".into();
        };
        if def.0 == "bullet" {
            return "•".into();
        }
        let counts = self.counters.entry(id).or_default();
        counts[i + 1..].fill(0);
        counts[i] = if counts[i] == 0 { def.2 } else { counts[i].saturating_add(1) };
        let mut text = def.1.clone();
        for (k, c) in counts.iter().enumerate().take(i + 1) {
            text = text.replace(&format!("%{}", k + 1), &(*c).max(1).to_string());
        }
        text
    }
}
