//! Resolve cached ShapeSheet values, including partial rows inherited from a master.
use super::{
    Font, Image, Path, Scene, Shape, geometry,
    package::{child, id, invalid, rel},
    text::{Fonts, Label, Layout},
};
use kokodoc_mupdf::{Matrix, Point, Rect, Result};
use roxmltree::{Document, Node};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

type N<'a> = Node<'a, 'a>;
fn named<'a>(n: N<'a>, tag: &str, name: &str) -> Option<N<'a>> {
    n.children().find(|c| c.has_tag_name(tag) && c.attribute("N") == Some(name))
}
fn val<'a>(n: N<'a>, key: &str) -> Option<&'a str> {
    named(n, "Cell", key)?.attribute("V").filter(|v| !matches!(*v, "Themed" | "Inh" | ""))
}
fn num(value: Option<&str>) -> Option<f32> {
    value?.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() <= 1.0e7)
}
fn ix(n: N<'_>) -> u32 {
    n.attribute("IX").and_then(|v| v.parse().ok()).unwrap_or_default()
}
fn deleted(n: N<'_>) -> bool {
    n.attribute("Del") == Some("1")
}

#[derive(Default)]
struct Values<'a> {
    nodes: Vec<N<'a>>,
}
impl<'a> Values<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.nodes.iter().find_map(|&node| val(node, key))
    }
    fn n(&self, key: &str, default: f32) -> f32 {
        num(self.get(key)).unwrap_or(default)
    }
    fn pt(&self, key: &str, default: f32) -> f32 {
        num(self.get(key)).map_or(default, |x| x * 72.)
    }
    fn flag(&self, key: &str) -> bool {
        self.n(key, 0.) != 0.
    }
    fn sections(&self, name: &str) -> BTreeMap<u32, Self> {
        let mut sections = BTreeMap::<u32, Self>::new();
        for n in self.nodes.iter().rev() {
            for c in n.children().filter(|c| c.has_tag_name("Section") && c.attribute("N") == Some(name)) {
                if deleted(c) {
                    sections.remove(&ix(c));
                } else {
                    sections.entry(ix(c)).or_default().nodes.insert(0, c);
                }
            }
        }
        sections
    }
    fn rows(&self) -> BTreeMap<u32, Self> {
        let mut rows = BTreeMap::<u32, Self>::new();
        for n in self.nodes.iter().rev() {
            for c in n.children().filter(|c| c.has_tag_name("Row")) {
                if deleted(c) {
                    rows.remove(&ix(c));
                } else {
                    rows.entry(ix(c)).or_default().nodes.insert(0, c);
                }
            }
        }
        rows
    }
}

pub(super) struct Library<'a> {
    masters: HashMap<u32, N<'a>>,
    styles: HashMap<u32, N<'a>>,
    colors: HashMap<u32, u32>,
}
fn hex(s: &str) -> Option<u32> {
    Some(0xff000000 | u32::from_str_radix(s.strip_prefix('#')?, 16).ok()?)
}

impl<'a> Library<'a> {
    pub fn new(doc: &'a Document<'a>, masters: &'a [(u32, Document<'a>)]) -> Self {
        let masters = masters
            .iter()
            .filter_map(|(i, m)| Some((*i, m.descendants().find(|n| n.has_tag_name("Shape"))?)))
            .collect();
        let styles =
            doc.descendants().filter(|n| n.has_tag_name("StyleSheet")).filter_map(|n| Some((id(n)?, n))).collect();
        let colors = doc
            .descendants()
            .filter(|n| n.has_tag_name("ColorEntry"))
            .filter_map(|n| Some((ix(n), hex(n.attribute("RGB")?)?)))
            .collect();
        Self { masters, styles, colors }
    }
    fn color(&self, value: Option<&str>, default: u32) -> u32 {
        let Some(v) = value else { return default };
        if let Some(rgb) = hex(v) {
            return rgb;
        }
        let Some(i) = v.parse::<u32>().ok() else { return default };
        let standard = [
            0, 0xffffff, 0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0xff00ff, 0x00ffff, 0x800000, 0x008000, 0x000080,
            0x808000, 0x800080, 0x008080, 0xc0c0c0, 0x808080,
        ];
        self.colors.get(&i).copied().or_else(|| standard.get(i as usize).map(|v| v | 0xff000000)).unwrap_or(default)
    }
    fn styled(&self, n: N<'a>, master: Option<N<'a>>, style: &str) -> Values<'a> {
        let mut nodes = vec![n];
        nodes.extend(master);
        let mut index = nodes.iter().find_map(|n| n.attribute(style)).unwrap_or("0");
        while let Some(&next) = index.parse().ok().and_then(|i: u32| self.styles.get(&i)) {
            if nodes.contains(&next) || nodes.len() > 16 {
                break;
            }
            nodes.push(next);
            let Some(parent) = next.attribute(style) else { break };
            index = parent;
        }
        Values { nodes }
    }
    pub fn page(
        &self,
        page: N<'a>,
        contents: N<'a>,
        fonts: &mut Fonts,
        media: &HashMap<String, Arc<Vec<u8>>>,
    ) -> Result<Scene> {
        if !contents.has_tag_name("PageContents") {
            return Err(invalid());
        }
        let sheet = Values { nodes: vec![child(page, "PageSheet").ok_or_else(invalid)?] };
        let width = sheet.pt("PageWidth", 612.);
        let height = sheet.pt("PageHeight", 792.);
        if !(0.1..=1.0e7).contains(&width) || !(0.1..=1.0e7).contains(&height) {
            return Err(invalid());
        }
        let name = page.attribute("Name").or(page.attribute("NameU")).unwrap_or("Visio").to_owned();
        let mut links = HashMap::<u32, [Option<u32>; 2]>::new();
        if let Some(connects) = child(contents, "Connects") {
            for c in connects.children().filter(|c| c.has_tag_name("Connect")) {
                let attr = |name| c.attribute(name).and_then(|s| s.parse::<u32>().ok());
                let end = match c.attribute("FromCell") {
                    Some("BeginX") => 0,
                    Some("EndX") => 1,
                    _ => continue,
                };
                if let Some(from) = attr("FromSheet") {
                    links.entry(from).or_default()[end] = attr("ToSheet");
                }
            }
        }
        let hidden = sheet
            .sections("Layer")
            .values()
            .flat_map(|sec| sec.rows())
            .filter_map(|(index, row)| (row.n("Visible", 1.) == 0.).then_some(index))
            .collect::<HashSet<_>>();
        let mut reader =
            Reader { library: self, fonts, media, links, hidden, shapes: Vec::new(), seen: HashSet::new() };
        reader.shapes(contents, None, None, Matrix::new(1., 0., 0., -1., 0., height), 0)?;
        Ok(Scene::new(name, width, height, reader.shapes))
    }

    fn font(&self, row: &Values, base: &Font) -> Font {
        let bits = row.n("Style", f32::from(base.bold as u8 + 2 * base.italic as u8)) as i32;
        let name = row.get("Font").filter(|s| s.parse::<u32>().is_err()).unwrap_or(&base.name);
        Font {
            name: name.into(),
            size: row.pt("Size", base.size).clamp(0.5, 2048.),
            color: self.color(row.get("Color"), base.color),
            bold: bits & 1 != 0,
            italic: bits & 2 != 0,
        }
    }

    fn label(&self, n: N<'a>, master: Option<N<'a>>, size: Point) -> Label {
        let v = self.styled(n, master, "TextStyle");
        let text = child(n, "Text").or_else(|| child(master?, "Text"));
        let mut content = String::new();
        let mut changes = Vec::new();
        if let Some(text) = text.filter(|_| !v.flag("HideText")) {
            let mut index = 0;
            for c in text.children() {
                if c.has_tag_name("cp") {
                    changes.push((index, ix(c)));
                }
                if (c.is_text() || c.has_tag_name("fld"))
                    && let Some(s) = c.text()
                {
                    content.push_str(s);
                    index += s.chars().count();
                }
            }
        }
        if content.ends_with('\n') {
            content.pop();
        }
        let rows = v.sections("Character").remove(&0).unwrap_or_default().rows();
        let base = rows.get(&0).map(|row| self.font(row, &Font::default())).unwrap_or_default();
        let mut font = base.clone();
        let mut spans = Vec::new();
        for (start, num) in changes {
            let next = if num == 0 {
                base.clone()
            } else {
                rows.get(&num).map_or_else(|| base.clone(), |r| self.font(r, &base))
            };
            if start == 0 {
                font = next;
            } else {
                spans.push((start, next));
            }
        }
        let paragraph = v.sections("Paragraph").remove(&0).unwrap_or_default().rows().remove(&0).unwrap_or_default();
        let spacing = paragraph.n("SpLine", -1.2);
        let tw = v.pt("TxtWidth", size.x).abs();
        let th = v.pt("TxtHeight", size.y).abs();
        let center = Point::new(
            v.pt("TxtPinX", size.x * 0.5) + tw * 0.5 - v.pt("TxtLocPinX", tw * 0.5),
            v.pt("TxtPinY", size.y * 0.5) + th * 0.5 - v.pt("TxtLocPinY", th * 0.5),
        );
        let background = match v.get("TextBkgnd") {
            Some(s) if s.starts_with('#') => self.color(Some(s), 0),
            _ => 0,
        };
        Label {
            text: content,
            font,
            spans,
            center,
            size: Point::new(tw, th),
            angle: v.n("TxtAngle", 0.),
            background,
            margins: ["LeftMargin", "TopMargin", "RightMargin", "BottomMargin"].map(|k| v.pt(k, 2.)),
            align: paragraph.n("HorzAlign", 1.) as u8,
            vertical: v.n("VerticalAlign", 1.) as u8,
            spacing: if spacing > 0. { spacing * 72. } else { spacing },
        }
    }
}

struct Reader<'a, 'b> {
    library: &'b Library<'a>,
    fonts: &'b mut Fonts,
    media: &'b HashMap<String, Arc<Vec<u8>>>,
    links: HashMap<u32, [Option<u32>; 2]>,
    hidden: HashSet<u32>,
    shapes: Vec<Arc<Shape>>,
    seen: HashSet<u32>,
}
impl<'a> Reader<'a, '_> {
    fn shapes(
        &mut self,
        parent: N<'a>,
        group: Option<N<'a>>,
        root: Option<u32>,
        matrix: Matrix,
        depth: usize,
    ) -> Result<()> {
        if depth > 64 {
            return Err(invalid());
        }
        let Some(shapes) = child(parent, "Shapes") else { return Ok(()) };
        for n in shapes.children().filter(|n| n.has_tag_name("Shape") && !deleted(*n)) {
            let number = id(n).ok_or_else(invalid)?;
            if !self.seen.insert(number) {
                return Err(invalid());
            }
            let master = n
                .attribute("Master")
                .and_then(|s| s.parse().ok())
                .and_then(|i: u32| self.library.masters.get(&i).copied())
                .or_else(|| {
                    let i = n.attribute("MasterShape")?.parse().ok()?;
                    group?.descendants().find(|c| c.has_tag_name("Shape") && id(*c) == Some(i))
                });
            let plain = Values { nodes: std::iter::once(n).chain(master).collect() };
            if plain
                .get("LayerMember")
                .is_some_and(|s| s.split(';').all(|s| s.parse().ok().is_some_and(|i: u32| self.hidden.contains(&i))))
            {
                continue;
            }
            let lines = self.library.styled(n, master, "LineStyle");
            let fills = self.library.styled(n, master, "FillStyle");
            let size = Point::new(plain.pt("Width", 72.), plain.pt("Height", 36.));
            let pin = Point::new(plain.pt("PinX", size.x * 0.5), plain.pt("PinY", size.y * 0.5));
            let local_pin = Point::new(plain.pt("LocPinX", size.x * 0.5), plain.pt("LocPinY", size.y * 0.5));
            let flip = |name| if plain.flag(name) { -1. } else { 1. };
            let paint = |v: &Values, name: &str, trans: &str, default: u32| {
                let alpha = ((1. - v.n(trans, 0.)).clamp(0., 1.) * 255.) as u32;
                (self.library.color(v.get(name), default) & 0xffffff) | (alpha << 24)
            };
            let line = if lines.n("LinePattern", 1.) == 0. {
                0
            } else {
                paint(&lines, "LineColor", "LineColorTrans", 0xff303030)
            };
            let fill = if fills.n("FillPattern", 1.) == 0. {
                0
            } else {
                paint(&fills, "FillForegnd", "FillForegndTrans", 0xffffffff)
            };
            let paths = paths(&plain, size);
            let image = child(n, "ForeignData")
                .and_then(rel)
                .map(|r| Image { data: self.media.get(r).cloned().unwrap_or_default(), added: None });
            let mut shape = Shape {
                id: number,
                root: root.unwrap_or(number),
                group: n.attribute("Type") == Some("Group"),
                size,
                pin,
                local_pin,
                angle: plain.n("Angle", 0.),
                flip: Point::new(flip("FlipX"), flip("FlipY")),
                parent: matrix,
                paths,
                label: self.library.label(n, master, size),
                image,
                layout: Arc::new(Layout::default()),
                bounds: Rect::EMPTY,
                fill,
                line,
                weight: lines.pt("LineWeight", 0.75).clamp(0.01, 1000.),
                dashed: lines.n("LinePattern", 1.) > 1.,
                arrows: [lines.flag("BeginArrow"), lines.flag("EndArrow")],
                route: Vec::new(),
                ends: self.links.remove(&number).unwrap_or_default(),
                kind: None,
            };
            if plain.get("BeginX").is_some() && plain.get("EndX").is_some() {
                let a = matrix.apply(Point::new(plain.pt("BeginX", 0.), plain.pt("BeginY", 0.)));
                let b = matrix.apply(Point::new(plain.pt("EndX", 0.), plain.pt("EndY", 0.)));
                let mut route = shape.world_paths().find(|p| p.len() >= 2).unwrap_or_else(|| vec![a, b]);
                route[0] = a;
                *route.last_mut().unwrap() = b;
                route.dedup_by(|p, q| (p.x - q.x).abs() + (p.y - q.y).abs() < 0.001);
                if route.len() >= 2 {
                    shape.route = route;
                }
            }
            shape.measure(self.fonts);
            let index = self.shapes.len();
            let transform = shape.transform();
            let group_id = shape.root;
            let is_group = shape.group;
            self.shapes.push(Arc::new(shape));
            if is_group {
                self.shapes(n, master, Some(group_id), transform, depth + 1)?;
                let bounds = self.shapes[index..].iter().fold(Rect::EMPTY, |r, s| r.union(&s.bounds));
                Arc::make_mut(&mut self.shapes[index]).bounds = bounds;
            }
        }
        Ok(())
    }
}

fn paths(v: &Values, size: Point) -> Vec<Path> {
    let mut paths = Vec::new();
    let master = v.nodes.get(1).copied();
    let ratio = |name, extent: f32| {
        master.and_then(|m| num(val(m, name))).filter(|n| n.abs() > 0.00001).map_or(1., |n| extent / (72. * n))
    };
    let sx = ratio("Width", size.x);
    let sy = ratio("Height", size.y);
    for section in v.sections("Geometry").values() {
        if section.flag("NoShow") {
            continue;
        }
        let mut points = Vec::new();
        let mut flush = |points: &mut Vec<Point>| {
            if points.len() > 1 {
                paths.push(Path {
                    points: std::mem::take(points),
                    fill: !section.flag("NoFill"),
                    line: !section.flag("NoLine"),
                });
            }
            points.clear();
        };
        for row in section.rows().values() {
            let kind = row.nodes.iter().find_map(|n| n.attribute("T")).unwrap_or("LineTo");
            let relative = kind.starts_with("Rel");
            let point = |x, y| {
                if relative {
                    Point::new(row.n(x, 0.) * size.x, row.n(y, 0.) * size.y)
                } else {
                    let coordinate = |name, factor| {
                        for &part in &row.nodes {
                            if let Some(value) = num(val(part, name)) {
                                let inherited = part.ancestors().find(|n| n.has_tag_name("Shape")) == master;
                                return value * 72. * if inherited { factor } else { 1. };
                            }
                        }
                        0.
                    };
                    Point::new(coordinate(x, sx), coordinate(y, sy))
                }
            };
            let p = point("X", "Y");
            match kind.trim_start_matches("Rel") {
                "MoveTo" => {
                    flush(&mut points);
                    points.push(p);
                }
                "Ellipse" => {
                    flush(&mut points);
                    let axis = |q: Point| Point::new(q.x - p.x, q.y - p.y);
                    points = geometry::ellipse(p, axis(point("A", "B")), axis(point("C", "D")));
                }
                "EllipticalArcTo" => geometry::arc(&mut points, point("A", "B"), p, row.n("C", 0.), row.n("D", 1.)),
                "ArcTo" if !points.is_empty() => {
                    let a = *points.last().unwrap();
                    let k = row.pt("A", 0.) / (p.x - a.x).hypot(p.y - a.y).max(0.001);
                    geometry::arc(
                        &mut points,
                        Point::new((a.x + p.x) * 0.5 + (a.y - p.y) * k, (a.y + p.y) * 0.5 + (p.x - a.x) * k),
                        p,
                        0.,
                        1.,
                    );
                }
                "CubBezTo" | "QuadBezTo" if !points.is_empty() => {
                    let start = *points.last().unwrap();
                    let a = point("A", "B");
                    let b = point("C", "D");
                    for i in 1..=24 {
                        let t = i as f32 / 24.;
                        let u = 1. - t;
                        let bez = |s: f32, a: f32, b: f32, e: f32| {
                            if kind.contains("Cub") {
                                u * u * u * s + 3. * u * u * t * a + 3. * u * t * t * b + t * t * t * e
                            } else {
                                u * u * s + 2. * u * t * a + t * t * e
                            }
                        };
                        points.push(Point::new(bez(start.x, a.x, b.x, p.x), bez(start.y, a.y, b.y, p.y)));
                    }
                }
                _ => points.push(p),
            }
        }
        flush(&mut points);
    }
    paths
}
