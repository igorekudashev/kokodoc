//! Byte-range patches. Untouched parts are copied compressed, and untouched nodes on a changed
//! sheet remain byte-for-byte identical (including extensions and formulas we do not interpret).
use super::{
    Font, Scene, Shape,
    package::{Package, child, id, invalid, rels_path, xml},
};
use kokodoc_mupdf::{Point, Result};
use roxmltree::Node;
use std::{collections::HashMap, fmt::Write, ops::Range, sync::Arc};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}
fn inches(pt: f32) -> String {
    (pt as f64 / 72.).to_string()
}
fn rgb(c: u32) -> String {
    format!("#{:06x}", c & 0xffffff)
}
fn cell(name: &str, value: &str) -> String {
    format!("<Cell N='{name}' V='{value}'/>")
}
fn calculated(name: &str, value: &str, formula: &str) -> String {
    format!("<Cell N='{name}' V='{value}' F='{formula}'/>")
}

fn line_formula(name: &str) -> Option<&'static str> {
    Some(match name {
        "Width" => "GUARD(EndX-BeginX)",
        "Height" => "GUARD(EndY-BeginY)",
        "PinX" => "GUARD((BeginX+EndX)/2)",
        "PinY" => "GUARD((BeginY+EndY)/2)",
        "LocPinX" | "TxtPinX" => "Width*0.5",
        "LocPinY" | "TxtPinY" => "Height*0.5",
        _ => return None,
    })
}

fn section(name: &str, body: &str) -> String {
    format!("<Section N='{name}'><Row IX='0'>{body}</Row></Section>")
}
fn label(s: &Shape) -> String {
    if s.text().is_empty() {
        return "<Text/>".into();
    }
    format!("<Text><cp IX='0'/><pp IX='0'/>{}\n</Text>", escape(s.text()))
}
fn edited_label(node: Node, old: &Shape, s: &Shape) -> String {
    if s.font() != old.font() || s.text().is_empty() {
        return label(s);
    }
    let shift = super::text::shifted(old.text(), s.text());
    let mut input = s.text().chars();
    let mut out = String::from("<Text>");
    let mut original = 0;
    let mut written = 0;
    for c in node.children() {
        if c.is_text() || c.has_tag_name("fld") {
            original += c.text().unwrap_or("").chars().count();
        } else if matches!(c.tag_name().name(), "cp" | "pp" | "tp") {
            let boundary = shift(original);
            out += &escape(&input.by_ref().take(boundary.saturating_sub(written)).collect::<String>());
            written = boundary;
            out += &c.document().input_text()[c.range()];
        }
    }
    out += &escape(&input.collect::<String>());
    out += "\n</Text>";
    out
}
fn font_cells(f: &Font) -> [(&'static str, String); 4] {
    [
        ("Font", escape(&f.name)),
        ("Color", rgb(f.color)),
        ("Size", inches(f.size)),
        ("Style", (u8::from(f.bold) + 2 * u8::from(f.italic)).to_string()),
    ]
}
fn foreign(s: &Shape) -> String {
    let Some(name) = s.image.as_ref().and_then(|im| im.added.as_deref()) else { return String::new() };
    let (rel, ext) = name.rsplit_once('.').unwrap();
    let format = match ext {
        "jpg" => "JPEG",
        "gif" => "GIF",
        "bmp" => "BMP",
        "tiff" => "TIFF",
        _ => "PNG",
    };
    format!(
        "<ForeignData ForeignType='Bitmap' CompressionType='{format}'><Rel xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships' r:id='{rel}'/></ForeignData>"
    )
}

#[derive(Default)]
struct Patches(Vec<(Range<usize>, String)>);
impl Patches {
    fn put(&mut self, range: Range<usize>, value: String) {
        self.0.push((range, value))
    }
    fn insert(&mut self, at: usize, value: String) {
        self.put(at..at, value)
    }
    fn append(&mut self, n: Node, body: String) {
        if body.is_empty() {
            return;
        }
        let input = n.document().input_text();
        let range = n.range();
        let s = &input[range.clone()];
        if s.ends_with("/>") {
            let location = range.end - 2..range.end;
            if let Some((_, previous)) = self.0.iter_mut().rev().find(|(r, _)| *r == location) {
                let at = previous.rfind("</").unwrap();
                previous.insert_str(at, &body);
            } else {
                self.put(location, format!(">{body}</{}>", n.tag_name().name()));
            }
        } else if let Some(at) = s.rfind("</") {
            self.insert(range.start + at, body);
        }
    }
    fn finish(mut self, source: &str) -> Result<Vec<u8>> {
        self.0.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::with_capacity(source.len() + 1024);
        let mut at = 0;
        for (range, value) in self.0 {
            out.push_str(source.get(at..range.start).ok_or_else(invalid)?);
            out.push_str(&value);
            at = range.end;
        }
        out.push_str(&source[at..]);
        // Never replace a file with malformed XML, even for an unfamiliar extension.
        xml(&out)?;
        Ok(out.into_bytes())
    }
    fn cells(&mut self, n: Node, cells: Vec<(&str, String, bool)>, formulas: &HashMap<&str, String>) {
        let mut extra = String::new();
        for (name, value, keep_formula) in cells {
            let old = n.children().find(|c| c.has_tag_name("Cell") && c.attribute("N") == Some(name));
            if let Some(formula) = formulas.get(name) {
                let body = calculated(name, &value, formula);
                if let Some(c) = old {
                    self.put(c.range(), body)
                } else {
                    extra.push_str(&body);
                }
                continue;
            }
            let Some(c) = old else {
                extra.push_str(&cell(name, &value));
                continue;
            };
            if let Some(v) = c.attribute_node("V") {
                self.put(v.range_value(), value);
            } else {
                self.insert(c.range().start + "<Cell".len(), format!(" V='{value}'"));
            }
            if !keep_formula && let Some(f) = c.attribute_node("F") {
                self.put(f.range(), String::new());
            }
        }
        if !extra.is_empty() {
            if let Some(next) = n.children().find(|c| c.is_element() && !c.has_tag_name("Cell")) {
                self.insert(next.range().start, extra);
            } else {
                self.append(n, extra);
            }
        }
    }
}

fn geometry(s: &Shape, inherited: usize) -> String {
    let mut out = String::from("<Section N='Geometry' IX='0'>");
    let line = s.is_line();
    out.push_str(&cell("NoFill", if line { "1" } else { "0" }));
    out.push_str(&cell("NoLine", "0"));
    if s.kind == Some(super::Kind::Ellipse) {
        let (w, h) = (s.size.x, s.size.y);
        out += "<Row T='Ellipse' IX='1'>";
        for (name, value, formula) in [
            ("X", w * 0.5, "Width*0.5"),
            ("Y", h * 0.5, "Height*0.5"),
            ("A", w, "Width"),
            ("B", h * 0.5, "Height*0.5"),
            ("C", w * 0.5, "Width*0.5"),
            ("D", h, "Height"),
        ] {
            out += &calculated(name, &inches(value), formula);
        }
        out += "</Row></Section>";
        return out;
    }
    let points = if line {
        let start = s.route[0];
        s.route.iter().map(|p| Point::new(p.x - start.x, start.y - p.y)).collect::<Vec<_>>()
    } else {
        s.paths[0].points.clone()
    };
    for (i, p) in points.iter().enumerate() {
        let kind = if i == 0 { "MoveTo" } else { "LineTo" };
        let (prefix, x, y) = if line {
            ("", inches(p.x), inches(p.y))
        } else {
            ("Rel", (p.x / s.size.x).to_string(), (p.y / s.size.y).to_string())
        };
        let last = line && i + 1 == points.len();
        let coordinates = if last {
            calculated("X", &x, "Width") + &calculated("Y", &y, "Height")
        } else {
            cell("X", &x) + &cell("Y", &y)
        };
        write!(out, "<Row T='{prefix}{kind}' IX='{}'>{coordinates}</Row>", i + 1).unwrap();
    }
    for i in points.len() + 1..=inherited {
        write!(out, "<Row T='LineTo' IX='{i}' Del='1'/>").unwrap();
    }
    out.push_str("</Section>");
    out
}

fn coordinates(s: &Shape) -> [(&'static str, f32); 12] {
    let label = &s.label;
    [
        ("PinX", s.pin.x),
        ("PinY", s.pin.y),
        ("Width", s.size.x),
        ("Height", s.size.y),
        ("LocPinX", s.local_pin.x),
        ("LocPinY", s.local_pin.y),
        ("TxtPinX", label.center.x),
        ("TxtPinY", label.center.y),
        ("TxtWidth", label.size.x),
        ("TxtHeight", label.size.y),
        ("TxtLocPinX", label.size.x / 2.),
        ("TxtLocPinY", label.size.y / 2.),
    ]
}
fn endpoint(s: &Shape, end: usize) -> [(&'static str, f32); 2] {
    let p = if end == 0 { s.route[0] } else { *s.route.last().unwrap() };
    if end == 0 { [("BeginX", p.x), ("BeginY", s.parent.f - p.y)] } else { [("EndX", p.x), ("EndY", s.parent.f - p.y)] }
}
fn trigger(end: usize) -> &'static str {
    if end == 0 { "BegTrigger" } else { "EndTrigger" }
}
fn trigger_formula(id: u32) -> String {
    format!("_XFTRIGGER(Sheet.{id}!EventXFMod)")
}
fn glue(end: usize) -> &'static str {
    if end == 0 {
        "_WALKGLUE(BegTrigger,EndTrigger,WalkPreference)"
    } else {
        "_WALKGLUE(EndTrigger,BegTrigger,WalkPreference)"
    }
}
fn new_shape(s: &Shape) -> String {
    let mut out = format!(
        "<Shape ID='{}' Type='{}' LineStyle='0' FillStyle='0' TextStyle='0'>",
        s.id,
        if s.picture() { "Foreign" } else { "Shape" }
    );
    for (name, pt) in coordinates(s) {
        let formula = if s.is_line() {
            line_formula(name)
        } else {
            match name {
                "LocPinX" | "TxtPinX" => Some("Width*0.5"),
                "LocPinY" | "TxtPinY" => Some("Height*0.5"),
                "TxtLocPinX" => Some("TxtWidth*0.5"),
                "TxtLocPinY" => Some("TxtHeight*0.5"),
                _ => None,
            }
        };
        out += &match formula {
            Some(f) => calculated(name, &inches(pt), f),
            None => cell(name, &inches(pt)),
        };
    }
    out += &cell("Angle", &s.angle.to_string());
    if s.is_line() {
        for end in 0..2 {
            if let Some(target) = s.ends[end] {
                out += &calculated(trigger(end), "2", &trigger_formula(target));
            }
            for (name, pt) in endpoint(s, end) {
                if s.ends[end].is_some() {
                    out += &calculated(name, &inches(pt), glue(end));
                } else {
                    out += &cell(name, &inches(pt));
                }
            }
        }
        out += &cell("EndArrow", if s.arrows[1] { "4" } else { "0" });
        out += &cell("TextBkgnd", "#ffffff");
    }
    out += &cell("LineWeight", &inches(s.weight));
    out += &cell("LineColor", &rgb(s.line));
    out += &cell("LinePattern", if s.line == 0 { "0" } else { "1" });
    out += &cell("FillForegnd", &rgb(s.fill));
    out += &cell("FillPattern", if s.fill == 0 || s.is_line() { "0" } else { "1" });
    out += &cell("VerticalAlign", "1");
    for name in ["LeftMargin", "RightMargin", "TopMargin", "BottomMargin"] {
        out += &cell(name, &inches(3.));
    }
    if s.picture() {
        out += &cell("ImgOffsetX", "0");
        out += &cell("ImgOffsetY", "0");
        out += &cell("ImgWidth", &inches(s.size.x));
        out += &cell("ImgHeight", &inches(s.size.y));
    }
    let body = font_cells(s.font()).iter().map(|(k, v)| cell(k, v)).collect::<String>();
    out += &section("Character", &body);
    out += &section("Paragraph", &cell("HorzAlign", &s.alignment().to_string()));
    out += &geometry(s, 0);
    if s.picture() {
        out += &foreign(s);
    } else {
        out += &label(s);
    }
    out += "</Shape>";
    out
}

fn patch_shape(p: &mut Patches, n: Node, old: &Shape, s: &Shape) {
    let mut cells = Vec::new();
    let mut formulas = HashMap::new();
    // Nested connectors move with their parent transform, not in local coordinates.
    let route = s.root == s.id && (s.route != old.route || s.ends != old.ends);
    let resized = s.size != old.size;
    for (i, (name, pt)) in coordinates(s).into_iter().enumerate() {
        if route
            && i < 6
            && let Some(f) = line_formula(name)
        {
            formulas.insert(name, f.into());
        }
        if route || pt != coordinates(old)[i].1 {
            cells.push((name, inches(pt), !route && i >= 4));
        }
    }
    if route || s.angle != old.angle {
        cells.push(("Angle", s.angle.to_string(), false));
    }
    for (name, pattern, from, to) in
        [("LineColor", "LinePattern", old.line, s.line), ("FillForegnd", "FillPattern", old.fill, s.fill)]
    {
        if from != to {
            cells.push((name, rgb(to), false));
            cells.push((pattern, if to == 0 { "0".into() } else { "1".into() }, false));
        }
    }
    if route {
        for end in 0..2 {
            let glued = s.ends[end].is_some() && s.ends[end] == old.ends[end];
            if s.ends[end] != old.ends[end] {
                let key = trigger(end);
                if let Some(id) = s.ends[end] {
                    formulas.insert(key, trigger_formula(id));
                    cells.push((key, "2".into(), false));
                } else {
                    cells.push((key, "0".into(), false));
                }
            }
            for (name, pt) in endpoint(s, end) {
                if !glued && s.ends[end].is_some() {
                    formulas.insert(name, glue(end).into());
                }
                cells.push((name, inches(pt), glued));
            }
        }
        cells.push(("FlipX", "0".into(), false));
        cells.push(("FlipY", "0".into(), false));
    }
    if resized && s.picture() {
        cells.push(("ImgWidth", inches(s.size.x), true));
        cells.push(("ImgHeight", inches(s.size.y), true));
    }
    p.cells(n, cells, &formulas);
    let insert_section = |p: &mut Patches, body: String| {
        if let Some(next) = n
            .children()
            .find(|c| matches!(c.tag_name().name(), "Text" | "Data1" | "Data2" | "Data3" | "ForeignData" | "Shapes"))
        {
            p.insert(next.range().start, body);
        } else {
            p.append(n, body);
        }
    };
    let section_node = |name| n.children().find(|c| c.has_tag_name("Section") && c.attribute("N") == Some(name));
    if route {
        let body = geometry(s, if n.has_attribute("Master") { 3 } else { 0 });
        if let Some(geo) = section_node("Geometry") { p.put(geo.range(), body) } else { insert_section(p, body) }
    } else if resized {
        for section in n
            .children()
            .filter(|n| n.has_tag_name("Section") && matches!(n.attribute("N"), Some("Geometry" | "Connection")))
        {
            for row in section
                .children()
                .filter(|r| r.has_tag_name("Row") && !r.attribute("T").unwrap_or("").starts_with("Rel"))
            {
                for c in row.children().filter(|c| c.has_tag_name("Cell")) {
                    let axis = match c.attribute("N") {
                        Some("X" | "A") => s.size.x / old.size.x,
                        Some("Y" | "B") => s.size.y / old.size.y,
                        Some("C") if row.attribute("T") == Some("Ellipse") => s.size.x / old.size.x,
                        Some("D") if row.attribute("T") == Some("Ellipse") => s.size.y / old.size.y,
                        _ => continue,
                    };
                    if let Some(v) = c.attribute_node("V")
                        && let Ok(value) = v.value().parse::<f64>()
                    {
                        p.put(v.range_value(), (value * axis as f64).to_string());
                    }
                }
            }
        }
    }
    if s.alignment() != old.alignment() {
        let value = s.alignment().to_string();
        let body = cell("HorzAlign", &value);
        if let Some(section) = section_node("Paragraph") {
            let mut first = false;
            for row in section.children().filter(|r| r.has_tag_name("Row") && r.attribute("Del") != Some("1")) {
                first |= row.attribute("IX").unwrap_or("0") == "0";
                p.cells(row, vec![("HorzAlign", value.clone(), false)], &HashMap::new());
            }
            if !first {
                p.append(section, format!("<Row IX='0'>{body}</Row>"));
            }
        } else {
            insert_section(p, section("Paragraph", &body));
        }
    }
    if s.font() != old.font() {
        let font = font_cells(s.font());
        let body = font.iter().map(|(k, v)| cell(k, v)).collect::<String>();
        if let Some(section) = section_node("Character") {
            if let Some(row) =
                section.children().find(|r| r.has_tag_name("Row") && r.attribute("IX").unwrap_or("0") == "0")
            {
                p.cells(row, font.into_iter().map(|(k, v)| (k, v, false)).collect(), &HashMap::new());
            } else {
                p.append(section, format!("<Row IX='0'>{body}</Row>"));
            }
        } else {
            insert_section(p, section("Character", &body));
        }
    }
    if s.text() != old.text() || s.font() != old.font() {
        if let Some(t) = child(n, "Text") {
            p.put(t.range(), edited_label(t, old, s));
        } else {
            insert_section(p, label(s));
        }
    }
    if let Some(data) = child(n, "ForeignData")
        && s.image.as_ref().is_some_and(|im| im.added.is_some())
    {
        p.put(data.range(), foreign(s));
    }
}

fn page(source: &str, original: &Scene, current: &Scene) -> Result<Vec<u8>> {
    let doc = xml(source)?;
    let root = doc.root_element();
    let shapes = child(root, "Shapes");
    let connects = child(root, "Connects");
    let mut p = Patches::default();
    if let Some(shapes) = shapes {
        for node in shapes.children().filter(|c| c.has_tag_name("Shape")) {
            let Some(number) = id(node) else { continue };
            let Some(old) = original.shape(number) else { continue };
            if let Some(s) = current.shape(number) {
                if !std::ptr::eq(old, s) {
                    patch_shape(&mut p, node, old, s);
                }
                if s.group {
                    for nested in node.descendants().skip(1).filter(|n| n.has_tag_name("Shape")) {
                        let Some(id) = id(nested) else { continue };
                        if let (Some(a), Some(b)) = (original.shape(id), current.shape(id))
                            && !std::ptr::eq(a, b)
                        {
                            patch_shape(&mut p, nested, a, b);
                        }
                    }
                }
            } else {
                p.put(node.range(), String::new());
            }
        }
    }
    let mut added = String::new();
    let mut links = String::new();
    for s in &current.shapes {
        if s.kind.is_some() {
            added += &new_shape(s);
        }
        for (index, target) in s.ends.iter().enumerate() {
            let Some(to) = target else { continue };
            if original.shape(s.id).is_some_and(|old| old.ends[index] == *target) {
                continue;
            }
            let (cell, part) = if index == 0 { ("BeginX", 9) } else { ("EndX", 12) };
            write!(
                links,
                "<Connect FromSheet='{}' FromCell='{cell}' FromPart='{part}' ToSheet='{to}' ToCell='PinX' ToPart='3'/>",
                s.id
            )
            .unwrap();
        }
    }
    if let Some(shapes) = shapes {
        p.append(shapes, added);
    } else if !added.is_empty() {
        let body = format!("<Shapes>{added}</Shapes>");
        if let Some(c) = connects { p.insert(c.range().start, body) } else { p.append(root, body) }
    }
    if let Some(connects) = connects {
        for c in connects.children().filter(|c| c.has_tag_name("Connect")) {
            let attr = |name| c.attribute(name).and_then(|s| s.parse::<u32>().ok());
            let (Some(from), Some(to)) = (attr("FromSheet"), attr("ToSheet")) else { continue };
            let end = match c.attribute("FromCell") {
                Some("BeginX") => Some(0),
                Some("EndX") => Some(1),
                _ => None,
            };
            let removed = |id| original.shape(id).is_some() && current.shape(id).is_none();
            if removed(from)
                || removed(to)
                || end.is_some_and(|i| current.shape(from).is_some_and(|s| s.ends[i] != Some(to)))
            {
                p.put(c.range(), String::new());
            }
        }
        p.append(connects, links);
    } else if !links.is_empty() {
        p.append(root, format!("<Connects>{links}</Connects>"));
    }
    p.finish(source)
}

pub(super) fn changes(package: &mut Package, scenes: &[Arc<Scene>]) -> Result<HashMap<String, Vec<u8>>> {
    let mut result = HashMap::new();
    let mut overrides = String::new();
    for (index, scene) in scenes.iter().enumerate() {
        let sheet = &package.sheets[index];
        if Arc::ptr_eq(scene, &sheet.original) {
            continue;
        }
        let original = sheet.original.clone();
        let path = sheet.path.clone();
        let src = package.string(&path)?;
        result.insert(path.clone(), page(&src, &original, scene)?);
        let mut rels = String::new();
        for s in &scene.shapes {
            let Some(image) = &s.image else { continue };
            let Some(name) = &image.added else { continue };
            let (key, ext) = name.rsplit_once('.').unwrap();
            let mime = if ext == "jpg" { "jpeg" } else { ext };
            let entry = format!("visio/media/{name}");
            if package.contains(&entry) {
                return Err(invalid());
            }
            write!(overrides, "<Override PartName='/{entry}' ContentType='image/{mime}'/>").unwrap();
            write!(rels,"<Relationship Id='{key}' Target='../media/{name}' Type='http://schemas.openxmlformats.org/officeDocument/2006/relationships/image'/>").unwrap();
            result.insert(entry, image.data.as_ref().clone());
        }
        if !rels.is_empty() {
            let file = rels_path(&path);
            let source = if package.contains(&file) {
                package.string(&file)?
            } else {
                "<Relationships xmlns='http://schemas.openxmlformats.org/package/2006/relationships'/>".into()
            };
            let mut p = Patches::default();
            p.append(xml(&source)?.root_element(), rels);
            result.insert(file, p.finish(&source)?);
        }
    }
    if !overrides.is_empty() {
        let file = "[Content_Types].xml";
        let source = package.string(file)?;
        let mut p = Patches::default();
        p.append(xml(&source)?.root_element(), overrides);
        result.insert(file.into(), p.finish(&source)?);
    }
    Ok(result)
}
