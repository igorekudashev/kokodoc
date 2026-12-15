//! Draws the contents of form fields.
//!
//! The frame and background of a field are kept from its present appearance; only the part between the marks
//! `/Tx BMC` and `EMC` is replaced, as the PDF standard intends. Text is always set in an embedded font, so it
//! looks the same in every program, in any language.

use std::collections::HashMap;
use std::fmt::Write;

use kokodoc_mupdf::sysfont::system_fonts;
use kokodoc_mupdf::{Document, Error, Matrix, Obj, Rect, Result};

use crate::content::fonts::face_id;
use crate::content::lexer::{Lexer, Op, Operand};
use crate::content::{FaceId, FontBook};

/// What a field shows.
pub(crate) enum Contents {
    Text(String),
    /// Lines of which some are chosen; `top` is the first one that is visible.
    List {
        options: Vec<String>,
        selected: Vec<usize>,
        top: usize,
    },
}

/// Look of the text in a field.
pub(crate) struct TextStyle {
    /// Name of the font in the resources of the form.
    font: String,
    /// 0: as large as fits.
    pub size: f32,
    /// Operators that set the colour.
    color: String,
    /// 0 left, 1 centre, 2 right.
    align: i64,
}

/// Distance between baselines as a fraction of the font size.
const PITCH: f32 = 1.15;
const SMALLEST: f32 = 4.0;
/// Beginning of the names of our fonts in the resources of appearances.
const PREFIX: &str = "Koko";

fn form(doc: &Document) -> Option<Obj<'_>> {
    doc.trailer().ok()?.get("Root")?.get("AcroForm")
}

/// Reads the default appearance, a small piece of content like `/Helv 12 Tf 0 g`.
pub(crate) fn text_style(doc: &Document, widget: &Obj) -> TextStyle {
    let from_form = |key: &str| form(doc).and_then(|f| f.get(key));
    let code = widget.get_inheritable("DA").or_else(|| from_form("DA")).and_then(|d| d.as_bytes()).unwrap_or_default();
    let align = widget.get_inheritable("Q").or_else(|| from_form("Q")).and_then(|q| q.as_int()).unwrap_or(0);
    let mut style = TextStyle { font: String::new(), size: 0.0, color: "0 g".into(), align };
    let (mut lexer, mut operands) = (Lexer::new(&code), Vec::new());
    while let Some((op, range)) = lexer.next_op(&mut operands) {
        match (op, &operands[..]) {
            (Op::Font, [Operand::Name(name), size]) => {
                style.font = name.clone();
                style.size = size.number().abs();
            }
            (Op::Gray(false) | Op::Rgb(false) | Op::Cmyk(false), _) => {
                style.color = String::from_utf8_lossy(&code[range]).into_owned();
            }
            _ => {}
        }
    }
    style
}

/// The installed font that comes closest to the one the form asks for.
fn face_for(doc: &Document, style: &TextStyle) -> Option<FaceId> {
    let fonts = system_fonts();
    let entry = form(doc).and_then(|f| f.get("DR")?.get("Font")?.get(&style.font));
    let base = entry.and_then(|f| f.get("BaseFont")?.as_name()).unwrap_or_else(|| style.font.clone());
    let name = base.split_once('+').map_or(base.as_str(), |(_, name)| name).to_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let (bold, italic) = (mentions(&["bold", "hebo", "tibo", "cobo"]), mentions(&["italic", "oblique"]));
    let family = if mentions(&["courier", "cour", "cobo"]) {
        Some("Courier New")
    } else if mentions(&["times", "tiro", "tibo"]) {
        Some("Times New Roman")
    } else if name.is_empty() || mentions(&["helv", "hebo", "arial"]) {
        Some("Arial")
    } else {
        None
    };
    let known = family.and_then(|f| fonts.find_in_family(f, bold, italic));
    let found = known.or_else(|| fonts.find(&base, bold, italic)).filter(|f| f.embeddable);
    found.or_else(|| fonts.find_in_family("Arial", bold, italic)).map(face_id)
}

/// A character with the font it is taken from.
#[derive(Clone, Copy)]
struct Letter {
    c: char,
    face: FaceId,
    glyph: u32,
    /// For font size 1.
    width: f32,
}

/// Characters that no installed font has are left out.
fn letters(fonts: &mut FontBook, face: FaceId, text: &str) -> Vec<Letter> {
    let letter = |c: char| {
        let c = if c == '\t' { ' ' } else { c };
        let (face, (glyph, width)) = match fonts.face_glyph(face, c) {
            Some(glyph) => (face, glyph),
            None => {
                let other = fonts.fallback_face(false, false, c)?;
                (other, fonts.face_glyph(other, c)?)
            }
        };
        Some(Letter { c, face, glyph, width })
    };
    text.chars().filter_map(letter).collect()
}

fn width(letters: &[Letter]) -> f32 {
    letters.iter().map(|l| l.width).sum()
}

/// Breaks a paragraph into lines that are not wider than `room`.
fn wrap(paragraph: &[Letter], room: f32) -> Vec<&[Letter]> {
    let mut lines = Vec::new();
    let (mut start, mut space, mut used, mut i) = (0, None, 0.0, 0);
    while i < paragraph.len() {
        used += paragraph[i].width;
        if paragraph[i].c == ' ' {
            space = Some(i);
        } else if used > room && i > start {
            // At the last space; words that are longer than a line are cut.
            let (end, next) = space.map_or((i, i), |s| (s, s + 1));
            lines.push(&paragraph[start..end]);
            (start, space, used, i) = (next, None, 0.0, next);
            continue;
        }
        i += 1;
    }
    lines.push(&paragraph[start..]);
    lines
}

/// Writes text operators and remembers which glyphs are needed.
#[derive(Default)]
struct Pen {
    code: String,
    /// Fonts in the order of their names in the resources, with their glyphs.
    fonts: Vec<(FaceId, HashMap<u32, char>)>,
}

impl Pen {
    /// Sets a line of text; the font changes only where it has to.
    fn line(&mut self, x: f32, y: f32, size: f32, letters: &[Letter]) {
        let _ = write!(self.code, "1 0 0 1 {x:.2} {y:.2} Tm ");
        for run in letters.chunk_by(|a, b| a.face == b.face) {
            let face = run[0].face;
            let number = self.fonts.iter().position(|(f, _)| *f == face).unwrap_or_else(|| {
                self.fonts.push((face, HashMap::new()));
                self.fonts.len() - 1
            });
            let _ = write!(self.code, "/{PREFIX}{number} {size:.2} Tf <");
            for letter in run {
                self.fonts[number].1.insert(letter.glyph, letter.c);
                let _ = write!(self.code, "{:04X}", letter.glyph);
            }
            self.code.push_str("> Tj\n");
        }
    }

    /// Embeds the fonts and adds them to the resources.
    fn embed_fonts(&self, doc: &Document, fonts: &mut FontBook, resources: &Obj) -> Result<()> {
        if self.fonts.is_empty() {
            return Ok(());
        }
        let dict = match resources.get("Font").filter(Obj::is_dict) {
            Some(dict) => dict.copy()?,
            None => doc.new_dict()?,
        };
        for (name, _) in dict.entries().iter().filter(|(name, _)| name.starts_with(PREFIX)) {
            dict.remove(name)?;
        }
        for (number, (face, glyphs)) in self.fonts.iter().enumerate() {
            let glyphs: Vec<(u32, char)> = glyphs.iter().map(|(g, c)| (*g, *c)).collect();
            dict.set(&format!("{PREFIX}{number}"), &fonts.embed(doc, *face, &glyphs)?)?;
        }
        resources.set("Font", &dict)
    }
}

/// Frame and background of a field.
struct Backdrop<'d> {
    /// Size of the box, upright.
    width: f32,
    height: f32,
    bounds: Rect,
    matrix: Matrix,
    /// What is drawn before and after the contents.
    before: Vec<u8>,
    after: Vec<u8>,
    resources: Obj<'d>,
    /// Width of the frame.
    frame: f32,
}

fn frame_width(widget: &Obj) -> f32 {
    let style = widget.get("BS");
    let width = style.as_ref().and_then(|s| s.get("W")?.as_real());
    let width = width.or_else(|| widget.get("Border")?.at(2)?.as_real()).unwrap_or(1.0).max(0.0);
    let is_raised = style.and_then(|s| s.get("S")?.as_name()).is_some_and(|s| s == "B" || s == "I");
    if is_raised { 2.0 * width } else { width }
}

/// Operators for a colour given as an array of 1, 3 or 4 numbers.
fn color(values: &[f32], stroke: bool) -> Option<String> {
    let op = match (values.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (4, false) => "k",
        (4, true) => "K",
        _ => return None,
    };
    Some(values.iter().map(|v| format!("{v} ")).collect::<String>() + op)
}

impl<'d> Backdrop<'d> {
    fn of(doc: &'d Document, widget: &Obj<'d>, cells: Option<usize>) -> Result<Self> {
        // The present look, if the place of the text is marked in it.
        if let Some(look) = widget.get("AP").and_then(|a| a.get("N")).filter(Obj::is_stream)
            && let Some(bounds) = look.get("BBox").and_then(|b| b.as_rect()).filter(|b| !b.is_empty())
            && let Ok(data) = look.stream()
            && let Some((start, end)) = marked_part(&data)
        {
            let resources = match look.get("Resources").filter(Obj::is_dict) {
                Some(resources) => resources.copy()?,
                None => doc.new_dict()?,
            };
            return Ok(Self {
                width: bounds.width(),
                height: bounds.height(),
                bounds,
                matrix: look.get("Matrix").and_then(|m| m.as_matrix()).unwrap_or_default(),
                before: data[..start].to_vec(),
                after: data[end..].to_vec(),
                resources,
                frame: frame_width(widget),
            });
        }
        Self::described(doc, widget, cells)
    }

    /// Draws what the widget says about its frame and colours. `cells`: number of boxes for single characters.
    fn described(doc: &'d Document, widget: &Obj<'d>, cells: Option<usize>) -> Result<Self> {
        let rect = widget.get("Rect").and_then(|r| r.as_rect()).unwrap_or(Rect::new(0.0, 0.0, 100.0, 20.0));
        let frame = frame_width(widget);
        let style = widget.get("MK");
        let turned = style.as_ref().and_then(|s| s.get("R")?.as_int()).unwrap_or(0).rem_euclid(360);
        let (w, h) = (rect.width(), rect.height());
        let (width, height, matrix) = match turned {
            90 => (h, w, Matrix::new(0.0, 1.0, -1.0, 0.0, w, 0.0)),
            180 => (w, h, Matrix::new(-1.0, 0.0, 0.0, -1.0, w, h)),
            270 => (h, w, Matrix::new(0.0, -1.0, 1.0, 0.0, 0.0, h)),
            _ => (w, h, Matrix::default()),
        };
        let colors = |key: &str| style.as_ref().and_then(|s| s.get(key)?.as_reals()).unwrap_or_default();
        let mut before = String::new();
        if let Some(fill) = color(&colors("BG"), false) {
            let _ = writeln!(before, "q {fill} 0 0 {width} {height} re f Q");
        }
        if let Some(stroke) = color(&colors("BC"), true).filter(|_| frame > 0.0) {
            let kind = widget.get("BS").and_then(|s| s.get("S")?.as_name()).unwrap_or_default();
            let line = if matches!(kind.as_str(), "B" | "I") { frame / 2.0 } else { frame };
            let (half, w, h) = (line / 2.0, width - line, height - line);
            let _ = match kind.as_str() {
                "U" => writeln!(before, "q {stroke} {line} w 0 {half} m {width} {half} l S Q"),
                "D" => writeln!(before, "q {stroke} [3] 0 d {line} w {half} {half} {w} {h} re S Q"),
                _ => writeln!(before, "q {stroke} {line} w {half} {half} {w} {h} re S Q"),
            };
            for i in 1..cells.unwrap_or(1).min(1000) {
                let x = width * i as f32 / cells.unwrap_or(1) as f32;
                let _ = writeln!(before, "q {stroke} {line} w {x} 0 m {x} {height} l S Q");
            }
        }
        Ok(Self {
            width,
            height,
            bounds: Rect::new(0.0, 0.0, width, height),
            matrix,
            before: before.into_bytes(),
            after: Vec::new(),
            resources: doc.new_dict()?,
            frame,
        })
    }

    /// Makes the appearance with the given contents.
    fn finish(self, doc: &'d Document, contents: &str) -> Result<Obj<'d>> {
        let numbers = |values: &[f32]| -> Result<Obj<'d>> {
            let array = doc.new_array()?;
            values.iter().try_for_each(|v| array.push(&doc.new_real(*v)?))?;
            Ok(array)
        };
        let (b, m) = (self.bounds, self.matrix);
        let dict = doc.new_dict()?;
        dict.set("Type", &doc.new_name("XObject")?)?;
        dict.set("Subtype", &doc.new_name("Form")?)?;
        dict.set("BBox", &numbers(&[b.x0, b.y0, b.x1, b.y1])?)?;
        dict.set("Matrix", &numbers(&[m.a, m.b, m.c, m.d, m.e, m.f])?)?;
        dict.set("Resources", &self.resources)?;
        // Content that other programs have written does not always end with a space.
        let data = [&self.before[..], b"\n", contents.as_bytes(), &self.after[..]].concat();
        doc.add_stream(&data, Some(&dict), false)
    }
}

/// Byte range of the marked contents, with its marks.
fn marked_part(data: &[u8]) -> Option<(usize, usize)> {
    let (mut lexer, mut operands) = (Lexer::new(data), Vec::new());
    let (mut depth, mut start) = (0, None);
    while let Some((op, range)) = lexer.next_op(&mut operands) {
        match op {
            Op::BeginMarked => {
                let is_text = matches!(operands.first(), Some(Operand::Name(name)) if name == "Tx");
                if start.is_none() && is_text {
                    (start, depth) = (Some(range.start), 0);
                } else {
                    depth += 1;
                }
            }
            Op::EndMarked => match start {
                Some(start) if depth == 0 => return Some((start, range.end)),
                _ => depth -= 1,
            },
            _ => {}
        }
    }
    None
}

/// Gives a text field or choice a new look.
pub(crate) fn draw_text(
    doc: &Document,
    fonts: &mut FontBook,
    widget: &Obj,
    contents: &Contents,
    multiline: bool,
    comb: Option<usize>,
) -> Result<()> {
    let style = text_style(doc, widget);
    let backdrop = Backdrop::of(doc, widget, comb)?;
    let face = face_for(doc, &style).ok_or_else(|| Error::new("no font is installed"))?;
    let metrics = fonts.face_metrics(face);
    let frame = backdrop.frame;
    let room = Room { width: backdrop.width, height: backdrop.height, frame, metrics };
    let mut pen = Pen::default();
    let mut behind = String::new();
    match contents {
        Contents::Text(text) if multiline => {
            let text = text.replace("\r\n", "\n");
            let paragraphs: Vec<_> = text.split(['\n', '\r']).map(|p| letters(fonts, face, p)).collect();
            room.paragraphs(&mut pen, &style, &paragraphs);
        }
        Contents::Text(text) => {
            let text = letters(fonts, face, &text.replace(['\n', '\r'], " "));
            match comb {
                Some(cells) => room.cells(&mut pen, &style, &text, cells),
                None => room.line(&mut pen, &style, &text),
            }
        }
        Contents::List { options, selected, top } => {
            let options: Vec<_> = options.iter().map(|o| letters(fonts, face, o)).collect();
            behind = room.list(&mut pen, &style, &options, selected, *top);
        }
    }
    pen.embed_fonts(doc, fonts, &backdrop.resources)?;
    let (x, y) = (backdrop.bounds.x0, backdrop.bounds.y0);
    let (w, h) = ((backdrop.width - 2.0 * frame).max(0.0), (backdrop.height - 2.0 * frame).max(0.0));
    let mut code = format!("/Tx BMC q 1 0 0 1 {x} {y} cm {frame} {frame} {w} {h} re W n\n{behind}");
    if !pen.code.is_empty() {
        let _ = writeln!(code, "BT {}\n{}ET", style.color, pen.code);
    }
    code.push_str("Q EMC\n");
    let looks = doc.new_dict()?;
    looks.set("N", &backdrop.finish(doc, &code)?)?;
    widget.set("AP", &looks)
}

/// Where text can be put.
struct Room {
    width: f32,
    height: f32,
    frame: f32,
    /// Ascender and descender of the font for size 1.
    metrics: (f32, f32),
}

impl Room {
    fn padding(&self) -> f32 {
        2.0 * self.frame.max(1.0)
    }

    fn free_width(&self) -> f32 {
        (self.width - 2.0 * self.padding()).max(1.0)
    }

    /// Left end of a line of text.
    fn start(&self, align: i64, text: f32) -> f32 {
        let free = self.width - text;
        let x = match align {
            1 => free / 2.0,
            2 => free - self.padding(),
            _ => 0.0,
        };
        // Text that is too long shows its beginning.
        x.max(self.padding())
    }

    /// Baseline of a single line in the middle.
    fn baseline(&self, size: f32) -> f32 {
        let (ascent, descent) = self.metrics;
        (self.height - (ascent + descent) * size) / 2.0
    }

    /// Largest size at which a line fits the height.
    fn size_for_height(&self) -> f32 {
        let (ascent, descent) = self.metrics;
        (self.height - 2.0 * self.frame) / ((ascent - descent) * PITCH)
    }

    fn line(&self, pen: &mut Pen, style: &TextStyle, text: &[Letter]) {
        let width = width(text);
        let size = match style.size {
            0.0 => self.size_for_height().min(self.free_width() / width.max(0.01)).max(SMALLEST),
            size => size,
        };
        if !text.is_empty() {
            pen.line(self.start(style.align, width * size), self.baseline(size), size, text);
        }
    }

    /// Every character in the middle of its own cell.
    fn cells(&self, pen: &mut Pen, style: &TextStyle, text: &[Letter], cells: usize) {
        let cell = self.width / cells.max(1) as f32;
        let widest = text.iter().map(|l| l.width).fold(0.1, f32::max);
        let size = match style.size {
            0.0 => self.size_for_height().min(cell / widest).max(SMALLEST),
            size => size,
        };
        for (i, letter) in text.iter().enumerate() {
            let x = cell * i as f32 + (cell - letter.width * size) / 2.0;
            pen.line(x, self.baseline(size), size, std::slice::from_ref(letter));
        }
    }

    fn paragraphs(&self, pen: &mut Pen, style: &TextStyle, paragraphs: &[Vec<Letter>]) {
        let wrapped = |size: f32| paragraphs.iter().flat_map(|p| wrap(p, self.free_width() / size)).collect::<Vec<_>>();
        let mut size = if style.size > 0.0 { style.size } else { 12.0 };
        let mut lines = wrapped(size);
        let free = self.height - 2.0 * self.padding();
        while style.size == 0.0 && size > SMALLEST && lines.len() as f32 * PITCH * size > free {
            size -= 0.5;
            lines = wrapped(size);
        }
        let mut y = self.height - self.padding() - self.metrics.0 * size;
        for line in lines {
            if !line.is_empty() {
                pen.line(self.start(style.align, width(line) * size), y, size, line);
            }
            y -= PITCH * size;
        }
    }

    /// Draws lines of a list and returns the marks behind the chosen ones.
    fn list(
        &self,
        pen: &mut Pen,
        style: &TextStyle,
        options: &[Vec<Letter>],
        selected: &[usize],
        top: usize,
    ) -> String {
        let size = if style.size > 0.0 { style.size } else { 12.0 };
        let row = PITCH * size;
        let visible = ((self.height - 2.0 * self.frame) / row).floor().max(1.0) as usize;
        // A chosen line must not be out of sight.
        let top = match selected.iter().min() {
            Some(&first) if first < top || first >= top + visible => first,
            _ => top.min(options.len().saturating_sub(1)),
        };
        let mut marks = String::new();
        for (i, option) in options.iter().enumerate().skip(top).take(visible) {
            let bottom = self.height - self.frame - row * (i - top + 1) as f32;
            if selected.contains(&i) {
                let (x, w) = (self.frame, self.width - 2.0 * self.frame);
                let _ = writeln!(marks, "0.6 0.757 0.855 rg {x} {bottom:.2} {w} {row:.2} re f");
            }
            if !option.is_empty() {
                let x = self.start(style.align, width(option) * size);
                pen.line(x, bottom - self.metrics.1 * size, size, option);
            }
        }
        marks
    }
}

/// Gives a check box or radio button without appearances the usual ones.
pub(crate) fn draw_button(doc: &Document, widget: &Obj, on: &str, is_radio: bool) -> Result<()> {
    let color = text_style(doc, widget).color;
    let states = doc.new_dict()?;
    for (name, is_on) in [(on, true), ("Off", false)] {
        let backdrop = Backdrop::described(doc, widget, None)?;
        let (w, h) = (backdrop.width, backdrop.height);
        let code = match (is_on, is_radio) {
            (false, _) => String::new(),
            (true, true) => format!("q {color} {}f Q\n", circle(w / 2.0, h / 2.0, 0.25 * w.min(h))),
            (true, false) => {
                let side = w.min(h);
                let (x, y) = ((w - side) / 2.0, (h - side) / 2.0);
                let corners = [(0.16, 0.48), (0.27, 0.58), (0.42, 0.4), (0.74, 0.82), (0.85, 0.73), (0.43, 0.2)];
                let path: Vec<String> =
                    corners.iter().map(|&(u, v)| format!("{} {}", x + u * side, y + v * side)).collect();
                format!("q {color} {} m {} l h f Q\n", path[0], path[1..].join(" l "))
            }
        };
        states.set(name, &backdrop.finish(doc, &code)?)?;
    }
    let looks = doc.new_dict()?;
    looks.set("N", &states)?;
    widget.set("AP", &looks)
}

fn circle(x: f32, y: f32, r: f32) -> String {
    // Distance of the control points of a curve that comes close to a quarter of a circle.
    let k = 0.5523 * r;
    let mut path = format!("{} {y} m ", x + r);
    for (cos, sin) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)] {
        for (along, across) in [(r, k), (k, r), (0.0, r)] {
            let _ = write!(path, "{} {} ", x + along * cos - across * sin, y + along * sin + across * cos);
        }
        path.push_str("c ");
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marked_contents_are_found() {
        let data = b"q 1 g 0 0 9 9 re f Q /Other BMC /Tx BMC q BT (EMC) Tj ET Q EMC EMC Q";
        let (start, end) = marked_part(data).unwrap();
        assert_eq!(&data[start..end], b"/Tx BMC q BT (EMC) Tj ET Q EMC");
        let nested = b"/Tx BMC /Span BMC EMC 1 g EMC 0 g";
        assert_eq!(marked_part(nested), Some((0, nested.len() - 4)));
        assert_eq!(marked_part(b"q BT (text) Tj ET Q"), None);
    }

    #[test]
    fn words_are_wrapped_and_long_ones_cut() {
        let lines = |text: &str, room: f32| -> Vec<String> {
            let letters: Vec<Letter> = text.chars().map(|c| Letter { c, face: 0, glyph: 0, width: 1.0 }).collect();
            wrap(&letters, room).iter().map(|l| l.iter().map(|l| l.c).collect()).collect()
        };
        assert_eq!(lines("one two three", 7.0), ["one two", "three"]);
        assert_eq!(lines("abcdefgh ij", 3.0), ["abc", "def", "gh", "ij"]);
        assert_eq!(lines("", 3.0), [""]);
        assert_eq!(lines("one  two", 4.0), ["one ", "two"]);
    }
}
