//! Runs a page's content streams and records where every glyph and image comes from.
//!
//! Only the state that influences text and images is tracked. The results must agree with what MuPDF
//! draws; `tests/content.rs` compares glyph positions with MuPDF's own text extraction.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use kokodoc_mupdf::{Document, Font, Matrix, Obj, Point, Quad, Rect, Result};

use super::lexer::{Lexer, Op, Operand};
use super::model::*;

/// Limits for hostile or extreme files.
const MAX_FORM_DEPTH: usize = 12;
const MAX_GLYPHS: usize = 2_000_000;
const MAX_FORM_BYTES: usize = 512 << 20;
/// Drawings can have millions of lines; tables have fewer.
const MAX_EDGES: usize = 2_000;
const MAX_RULES: usize = 20_000;

/// Builds the model of a page.
pub fn read_page(doc: &Document, index: usize) -> Result<PageModel> {
    let page = doc.page_object(index)?;
    let (data, parts) = page_streams(&page)?;
    let resources = page.get_inheritable("Resources");
    let media = page.get_inheritable("MediaBox").and_then(|b| b.as_rect()).unwrap_or(Rect::new(0.0, 0.0, 612.0, 792.0));
    let clip = match page.get_inheritable("CropBox").and_then(|b| b.as_rect()) {
        Some(crop) if !crop.intersect(&media).is_empty() => crop.intersect(&media),
        _ => media,
    };

    let mut run =
        Interpreter { doc, model: PageModel::default(), fonts: HashMap::new(), loaded: Vec::new(), form_bytes: 0 };
    run.model.object = page.number().unwrap_or(0);
    run.model.scopes.push(Scope { data: Arc::new(data), kind: ScopeKind::Page { parts } });
    let state = State::new(clip);
    run.scope(0, resources, state, &mut Vec::new());
    Ok(run.model)
}

/// Joins the page's content streams. They are separated by a line feed, as the specification demands.
fn page_streams(page: &Obj) -> Result<(Vec<u8>, Vec<StreamPart>)> {
    let mut data = Vec::new();
    let mut parts = Vec::new();
    let Some(contents) = page.get("Contents") else { return Ok((data, parts)) };
    let streams = if contents.is_array() { contents.items() } else { vec![contents] };
    for stream in streams {
        // A missing or damaged part is skipped like in other viewers.
        let Ok(bytes) = stream.stream() else { continue };
        let start = data.len();
        data.extend_from_slice(&bytes);
        parts.push(StreamPart { object: stream.number().unwrap_or(0), range: start..data.len() });
        data.push(b'\n');
    }
    Ok((data, parts))
}

#[derive(Clone)]
struct State {
    ctm: Matrix,
    clip: Rect,
    font: Option<usize>,
    font_name: Arc<str>,
    size: f32,
    char_space: f32,
    word_space: f32,
    horizontal_scale: f32,
    leading: f32,
    rise: f32,
    render_mode: i32,
    fill: ColorState,
    stroke: ColorState,
    line_width: f32,
}

#[derive(Clone)]
struct ColorState {
    color: Color,
    /// The `cs` operator in force, repeated before `scn` when the colour is reproduced.
    space_code: Arc<[u8]>,
    space: Space,
}

#[derive(Clone, Copy, PartialEq)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// Spot colours and patterns: shown as grey in the user interface, reproduced exactly on the page.
    Unknown,
}

impl ColorState {
    fn black() -> Self {
        Self {
            color: Color { code: Arc::from(&b""[..]), rgb: [0; 3] },
            space_code: Arc::from(&b""[..]),
            space: Space::Gray,
        }
    }
}

impl State {
    fn new(clip: Rect) -> Self {
        Self {
            ctm: Matrix::IDENTITY,
            clip,
            font: None,
            font_name: Arc::from(""),
            size: 0.0,
            char_space: 0.0,
            word_space: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render_mode: 0,
            fill: ColorState { color: Color { code: Arc::from(&b"0 g"[..]), rgb: [0; 3] }, ..ColorState::black() },
            stroke: ColorState { color: Color { code: Arc::from(&b"0 G"[..]), rgb: [0; 3] }, ..ColorState::black() },
            line_width: 1.0,
        }
    }
}

/// An open `q`.
struct Saved {
    state: State,
    /// Offset right after the `q` operator.
    start: usize,
    paints: usize,
    /// Index in [`PageModel::blocks`], assigned when the first text or image appears inside.
    block: Option<usize>,
}

struct Interpreter<'d> {
    doc: &'d Document,
    model: PageModel,
    /// Object number -> index in `loaded` and `model.fonts`.
    fonts: HashMap<i32, usize>,
    loaded: Vec<Rc<Font<'d>>>,
    form_bytes: usize,
}

impl<'d> Interpreter<'d> {
    fn scope(&mut self, scope: usize, resources: Option<Obj<'d>>, initial: State, active_forms: &mut Vec<i32>) {
        let data = self.model.scopes[scope].data.clone();
        let mut lexer = Lexer::new(&data);
        let mut operands = Vec::new();
        self.model.scope_starts.push((initial.ctm, initial.clip));
        self.model.scope_ends.push(ScopeEnd { ctm: initial.ctm, clip: initial.clip, open: 0 });
        let mut s = initial;
        let mut stack: Vec<Saved> = Vec::new();
        let (mut tm, mut tlm) = (Matrix::IDENTITY, Matrix::IDENTITY);
        // Show operation whose end position has not been replaced by a positioning operator yet.
        let mut open_show: Option<usize> = None;
        let mut shared: Option<Arc<TextState>> = None;
        let mut path = Rect::EMPTY;
        // Straight edges of the path, for finding borders of tables.
        let mut edges: Vec<Rect> = Vec::new();
        let mut last_point = Point::default();
        let mut clip_pending = false;
        let mut local_fonts: HashMap<String, Option<usize>> = HashMap::new();
        let font_dict = resources.as_ref().and_then(|r| r.get("Font"));
        let xobjects = resources.as_ref().and_then(|r| r.get("XObject"));
        let spaces = resources.as_ref().and_then(|r| r.get("ColorSpace"));
        let gstates = resources.as_ref().and_then(|r| r.get("ExtGState"));

        while let Some((op, range)) = lexer.next_op(&mut operands) {
            let num = |i: usize| operands.get(i).map_or(0.0, Operand::number);
            let name = |i: usize| match operands.get(i) {
                Some(Operand::Name(n)) => Some(n.as_str()),
                _ => None,
            };
            // Any change of the text attributes invalidates the shared copy.
            if !matches!(
                op,
                Op::Move
                    | Op::MoveSetLeading
                    | Op::TextMatrix
                    | Op::NextLine
                    | Op::Show
                    | Op::ShowArray
                    | Op::ShowNextLine
            ) {
                shared = None;
            }
            match op {
                Op::Save => {
                    stack.push(Saved { state: s.clone(), start: range.end, paints: 0, block: None });
                }
                Op::Restore => {
                    if let Some(saved) = stack.pop() {
                        self.close_block(&saved, range.end);
                        if let Some(outer) = stack.last_mut() {
                            outer.paints += saved.paints;
                        }
                        s = saved.state;
                    }
                }
                Op::Concat => s.ctm = Matrix::new(num(0), num(1), num(2), num(3), num(4), num(5)).then(&s.ctm),
                Op::LineWidth => s.line_width = num(0),
                Op::ExtGState => {
                    // /Font inside a graphics state dictionary is rare but legal.
                    let font = name(0)
                        .and_then(|n| gstates.as_ref()?.get(n))
                        .and_then(|g| g.get("Font"))
                        .and_then(|f| Some((f.at(0)?, f.at(1)?.as_real()?)));
                    if let Some((dict, size)) = font {
                        s.font = self.font(&dict, resources.as_ref(), "", scope);
                        s.font_name = Arc::from("");
                        s.size = size;
                    }
                }

                Op::MoveTo | Op::LineTo => {
                    let point = Point::new(num(0), num(1));
                    path.include(point);
                    if op == Op::LineTo && edges.len() < MAX_EDGES {
                        let mut edge = Rect::EMPTY;
                        edge.include(last_point);
                        edge.include(point);
                        edges.push(edge);
                    }
                    last_point = point;
                }
                Op::CurveTo | Op::CurveShort => {
                    for i in 0..operands.len() / 2 {
                        path.include(Point::new(num(2 * i), num(2 * i + 1)));
                    }
                }
                Op::Rect => {
                    let mut area = Rect::EMPTY;
                    area.include(Point::new(num(0), num(1)));
                    area.include(Point::new(num(0) + num(2), num(1) + num(3)));
                    path = path.union(&area);
                    if edges.len() < MAX_EDGES {
                        edges.push(Rect { y1: area.y0, ..area });
                        edges.push(Rect { y0: area.y1, ..area });
                        edges.push(Rect { x1: area.x0, ..area });
                        edges.push(Rect { x0: area.x1, ..area });
                    }
                }
                Op::ClosePath => {}
                Op::Clip => clip_pending = true,
                Op::Paint => {
                    if clip_pending {
                        // An empty path clips everything away.
                        s.clip = if path.x0 <= path.x1 {
                            s.clip.intersect(&s.ctm.apply_rect(&path))
                        } else {
                            Rect::default()
                        };
                        clip_pending = false;
                    }
                    if &data[range.end - 1..range.end] != b"n" {
                        if let Some(top) = stack.last_mut() {
                            top.paints += 1;
                        }
                        self.rules(&edges, &s.ctm);
                    }
                    path = Rect::EMPTY;
                    edges.clear();
                }
                Op::Shading => {
                    if let Some(top) = stack.last_mut() {
                        top.paints += 1;
                    }
                }

                Op::BeginText => {
                    tm = Matrix::IDENTITY;
                    tlm = tm;
                    open_show = None;
                }
                Op::EndText => open_show = None,
                Op::CharSpace => s.char_space = num(0),
                Op::WordSpace => s.word_space = num(0),
                Op::HorizScale => s.horizontal_scale = num(0) / 100.0,
                Op::Leading => s.leading = num(0),
                Op::RenderMode => s.render_mode = num(0) as i32,
                Op::Rise => s.rise = num(0),
                Op::Font => {
                    if let Some(n) = name(0) {
                        let known = local_fonts.get(n).copied();
                        s.font = known.unwrap_or_else(|| {
                            let font = font_dict
                                .as_ref()
                                .and_then(|f| f.get(n))
                                .and_then(|d| self.font(&d, resources.as_ref(), n, scope));
                            local_fonts.insert(n.to_owned(), font);
                            font
                        });
                        s.font_name = Arc::from(n);
                    }
                    s.size = num(1);
                }
                Op::Move | Op::MoveSetLeading | Op::NextLine => {
                    if op == Op::MoveSetLeading {
                        s.leading = -num(1);
                    }
                    let (x, y) = if op == Op::NextLine { (0.0, -s.leading) } else { (num(0), num(1)) };
                    tlm = Matrix::translate(x, y).then(&tlm);
                    tm = tlm;
                    open_show = None;
                }
                Op::TextMatrix => {
                    tlm = Matrix::new(num(0), num(1), num(2), num(3), num(4), num(5));
                    tm = tlm;
                    open_show = None;
                }
                Op::Show | Op::ShowArray | Op::ShowNextLine | Op::ShowNextLineSpaced => {
                    let kind = match op {
                        Op::ShowNextLine => ShowKind::NextLine,
                        Op::ShowNextLineSpaced => ShowKind::NextLineSpaced,
                        _ => ShowKind::Plain,
                    };
                    if kind == ShowKind::NextLineSpaced {
                        s.word_space = num(0);
                        s.char_space = num(1);
                    }
                    if kind != ShowKind::Plain {
                        tlm = Matrix::translate(0.0, -s.leading).then(&tlm);
                        tm = tlm;
                    } else if let Some(previous) = open_show {
                        self.model.shows[previous].end_is_used = true;
                    }
                    let items = match operands.pop() {
                        Some(Operand::String(text)) => vec![ShowItem::Text(text)],
                        Some(Operand::Array(list)) => list
                            .into_iter()
                            .filter_map(|o| match o {
                                Operand::String(text) => Some(ShowItem::Text(text)),
                                Operand::Number(n) => Some(ShowItem::Offset(n as f32)),
                                _ => None,
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    let state = shared.get_or_insert_with(|| Arc::new(text_state(&s))).clone();
                    if let Some(top) = stack.last_mut() {
                        top.paints += 1;
                    }
                    let show = Show {
                        scope,
                        block: self.open_blocks(&mut stack),
                        range,
                        kind,
                        items,
                        state,
                        line_matrix: tlm,
                        text_matrix: tm,
                        advance: 0.0,
                        end_is_used: false,
                        glyphs: 0..0,
                    };
                    open_show = Some(self.model.shows.len());
                    tm = self.show(show);
                    if self.model.glyphs.len() > MAX_GLYPHS {
                        self.model.truncated = true;
                        return;
                    }
                }

                Op::ColorSpace(stroke) => {
                    let space = name(0).map_or(Space::Unknown, |n| color_space(n, spaces.as_ref()));
                    let target = if stroke { &mut s.stroke } else { &mut s.fill };
                    let code: Arc<[u8]> = Arc::from(&data[range]);
                    let rgb = if space == Space::Unknown { [96; 3] } else { [0; 3] };
                    *target = ColorState { color: Color { code: code.clone(), rgb }, space_code: code, space };
                }
                Op::Color(stroke) => {
                    let target = if stroke { &mut s.stroke } else { &mut s.fill };
                    let values: Vec<f32> = operands.iter().map(Operand::number).collect();
                    let mut code = target.space_code.to_vec();
                    code.push(b' ');
                    code.extend_from_slice(&data[range]);
                    target.color = Color { code: code.into(), rgb: to_rgb(target.space, &values) };
                }
                Op::Gray(stroke) | Op::Rgb(stroke) | Op::Cmyk(stroke) => {
                    let space = match op {
                        Op::Gray(_) => Space::Gray,
                        Op::Rgb(_) => Space::Rgb,
                        _ => Space::Cmyk,
                    };
                    let target = if stroke { &mut s.stroke } else { &mut s.fill };
                    let values: Vec<f32> = operands.iter().map(Operand::number).collect();
                    *target = ColorState {
                        color: Color { code: Arc::from(&data[range]), rgb: to_rgb(space, &values) },
                        space_code: Arc::from(&b""[..]),
                        space,
                    };
                }

                Op::XObject => {
                    let Some(n) = name(0) else { continue };
                    let Some(object) = xobjects.as_ref().and_then(|x| x.get(n)) else { continue };
                    if object.get("Subtype").is_some_and(|t| t.is_name("Image")) {
                        self.image(scope, range, Some((n, &object)), &s, &mut stack);
                    } else if object.get("Subtype").is_some_and(|t| t.is_name("Form")) {
                        if let Some(top) = stack.last_mut() {
                            top.paints += 2; // never a lone image
                        }
                        self.open_blocks(&mut stack);
                        self.form(scope, range, n, &object, resources.as_ref(), &s, active_forms);
                    }
                }
                Op::InlineImage => self.image(scope, range, None, &s, &mut stack),
                Op::BeginMarked | Op::EndMarked | Op::Other => {}
            }
        }
        self.model.scope_ends[scope] = ScopeEnd { ctm: s.ctm, clip: s.clip, open: stack.len() };
        // Blocks left open by a damaged stream end with it.
        for saved in &stack {
            self.close_block(saved, data.len());
        }
    }

    /// Remembers the horizontal and vertical edges of a path that was drawn.
    fn rules(&mut self, edges: &[Rect], ctm: &Matrix) {
        for edge in edges {
            if self.model.rules.len() >= MAX_RULES {
                return;
            }
            let on_page = ctm.apply_rect(edge);
            let (width, height) = (on_page.width(), on_page.height());
            if width.min(height) < 1.0 && width.max(height) > 5.0 {
                self.model.rules.push(on_page);
            }
        }
    }

    /// Registers the enclosing `q` blocks and returns the innermost one.
    fn open_blocks(&mut self, stack: &mut [Saved]) -> Option<usize> {
        let mut parent = None;
        for saved in stack {
            parent = Some(*saved.block.get_or_insert_with(|| {
                self.model.blocks.push(Block {
                    parent,
                    range: saved.start..usize::MAX,
                    ctm: saved.state.ctm,
                    clip: saved.state.clip,
                    paints: 0,
                });
                self.model.blocks.len() - 1
            }));
        }
        parent
    }

    fn close_block(&mut self, saved: &Saved, end: usize) {
        if let Some(block) = saved.block {
            self.model.blocks[block].range.end = end;
            self.model.blocks[block].paints = saved.paints;
        }
    }

    fn image(
        &mut self,
        scope: usize,
        range: std::ops::Range<usize>,
        source: Option<(&str, &Obj<'_>)>,
        s: &State,
        stack: &mut [Saved],
    ) {
        let name = source.map(|(n, _)| n.to_owned());
        let object = source.and_then(|(_, obj)| obj.number());
        let backdrop = stack.last().filter(|saved| saved.paints == 0).and_then(|saved| {
            let outer = &saved.state;
            let data = &self.model.scopes[scope].data;
            let mut face = super::backdrop::Backdrop::find(data, range.end, s.ctm, outer.ctm)?;
            if !source?.1.get("SMask")?.is_stream() {
                return None;
            }
            // A colour or line width may be inherited from the preceding diagram block.
            let mut preview = outer.fill.color.code.to_vec();
            preview.push(b' ');
            preview.extend_from_slice(&outer.stroke.color.code);
            preview.extend_from_slice(format!(" {} w ", outer.line_width).as_bytes());
            preview.append(&mut face.preview);
            face.preview = preview;
            Some(Box::new(face))
        });
        if let Some(top) = stack.last_mut() {
            top.paints += 1;
        }
        let block = self.open_blocks(stack);
        self.model.images.push(PlacedImage {
            scope,
            range,
            name,
            object,
            matrix: s.ctm,
            clip: s.clip,
            block,
            backdrop,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn form(
        &mut self,
        parent: usize,
        call: std::ops::Range<usize>,
        name: &str,
        form: &Obj<'d>,
        inherited: Option<&Obj<'d>>,
        s: &State,
        active: &mut Vec<i32>,
    ) {
        let Some(object) = form.number() else { return };
        if active.len() >= MAX_FORM_DEPTH || active.contains(&object) {
            return;
        }
        let Ok(data) = form.stream() else { return };
        self.form_bytes += data.len();
        if self.form_bytes > MAX_FORM_BYTES {
            self.model.truncated = true;
            return;
        }
        let mut state = s.clone();
        if let Some(m) = form.get("Matrix").and_then(|m| m.as_matrix()) {
            state.ctm = m.then(&state.ctm);
        }
        if let Some(bbox) = form.get("BBox").and_then(|b| b.as_rect()) {
            state.clip = state.clip.intersect(&state.ctm.apply_rect(&bbox));
        }
        let scope = self.model.scopes.len();
        self.model.scopes.push(Scope {
            data: Arc::new(data),
            kind: ScopeKind::Form { object, name: name.to_owned(), parent, call },
        });
        active.push(object);
        self.scope(scope, form.get("Resources").or_else(|| inherited.cloned()), state, active);
        active.pop();
    }

    /// Index of a font in the model, loading it on first use.
    fn font(&mut self, dict: &Obj<'d>, resources: Option<&Obj<'d>>, name: &str, scope: usize) -> Option<usize> {
        let object = dict.number();
        if let Some(&known) = object.as_ref().and_then(|o| self.fonts.get(o)) {
            return Some(known);
        }
        let font = self.doc.load_font(dict, resources).ok()?;
        let info = font.info().ok()?;
        let index = self.loaded.len();
        self.model.fonts.push(FontEntry {
            object,
            found: (scope, name.to_owned()),
            base_font: dict.get("BaseFont").and_then(|b| b.as_name()).unwrap_or_default(),
            info,
        });
        self.loaded.push(Rc::new(font));
        if let Some(o) = object {
            self.fonts.insert(o, index);
        }
        Some(index)
    }

    /// Places the glyphs of a show operation and returns the text matrix after it.
    fn show(&mut self, mut show: Show) -> Matrix {
        let index = self.model.shows.len();
        let first = self.model.glyphs.len();
        let state = show.state.clone();
        let tm = show.text_matrix;
        let mut x = 0.0f32;
        if let Some(f) = state.font {
            let font = self.loaded[f].clone();
            let vertical = self.model.fonts[f].info.vertical;
            let (ascent, descent) = line_metrics(&self.model.fonts[f].info);
            let scale = state.horizontal_scale;
            for (item, content) in show.items.iter().enumerate() {
                let text = match content {
                    ShowItem::Offset(n) => {
                        x -= n / 1000.0 * state.size * if vertical { 1.0 } else { scale };
                        continue;
                    }
                    ShowItem::Text(text) => text,
                };
                let mut byte = 0;
                for glyph in font.decode(text).unwrap_or_default() {
                    let width = if vertical { glyph.vertical.2 } else { glyph.width };
                    let spacing = state.char_space + if glyph.word_space { state.word_space } else { 0.0 };
                    let advance = (width * state.size + spacing) * if vertical { 1.0 } else { scale };
                    let m = if vertical {
                        // Vertical writing: the pen moves along y and the glyph hangs from its top centre.
                        let shift = Matrix::translate(-glyph.vertical.0, -glyph.vertical.1);
                        let cell = Matrix::new(state.size * scale, 0.0, 0.0, state.size, 0.0, state.rise + x);
                        shift.then(&cell).then(&tm).then(&state.ctm)
                    } else {
                        show.glyph_matrix(x)
                    };
                    let cell = Rect::new(0.0, descent, glyph.width, ascent);
                    let corner = |x: f32, y: f32| m.apply(Point::new(x, y));
                    self.model.glyphs.push(PlacedGlyph {
                        show: index,
                        item,
                        byte,
                        glyph,
                        x,
                        advance,
                        origin: corner(0.0, 0.0),
                        quad: Quad {
                            ul: corner(cell.x0, cell.y1),
                            ur: corner(cell.x1, cell.y1),
                            ll: corner(cell.x0, cell.y0),
                            lr: corner(cell.x1, cell.y0),
                        },
                    });
                    byte += usize::from(glyph.code_len);
                    x += advance;
                }
            }
            show.advance = x;
            show.glyphs = first..self.model.glyphs.len();
            self.model.shows.push(show);
            return if vertical { Matrix::translate(0.0, x) } else { Matrix::translate(x, 0.0) }.then(&tm);
        }
        show.glyphs = first..first;
        self.model.shows.push(show);
        tm
    }
}

/// Ascender and descender as fractions of the font size; damaged fonts get typical values.
pub fn line_metrics(info: &kokodoc_mupdf::FontInfo) -> (f32, f32) {
    let (mut ascent, mut descent) = (info.ascent, info.descent);
    if !(0.3..=1.6).contains(&ascent) {
        ascent = 0.8;
    }
    if !(-0.8..=0.0).contains(&descent) || descent == 0.0 {
        descent = -0.2;
    }
    (ascent, descent)
}

fn text_state(s: &State) -> TextState {
    TextState {
        font: s.font,
        font_name: s.font_name.clone(),
        size: s.size,
        char_space: s.char_space,
        word_space: s.word_space,
        horizontal_scale: s.horizontal_scale,
        rise: s.rise,
        render_mode: s.render_mode,
        fill: s.fill.color.clone(),
        stroke: s.stroke.color.clone(),
        ctm: s.ctm,
        clip: s.clip,
    }
}

fn color_space(name: &str, dict: Option<&Obj>) -> Space {
    match name {
        "DeviceGray" | "G" | "CalGray" => return Space::Gray,
        "DeviceRGB" | "RGB" | "CalRGB" => return Space::Rgb,
        "DeviceCMYK" | "CMYK" => return Space::Cmyk,
        "Pattern" => return Space::Unknown,
        _ => {}
    }
    let Some(space) = dict.and_then(|d| d.get(name)) else { return Space::Unknown };
    if let Some(alias) = space.as_name() {
        return color_space(&alias, None);
    }
    match space.at(0).and_then(|n| n.as_name()).as_deref() {
        Some("ICCBased") => match space.at(1).and_then(|s| s.get("N")).and_then(|n| n.as_int()) {
            Some(1) => Space::Gray,
            Some(3) => Space::Rgb,
            Some(4) => Space::Cmyk,
            _ => Space::Unknown,
        },
        Some("CalGray") => Space::Gray,
        Some("CalRGB") => Space::Rgb,
        _ => Space::Unknown,
    }
}

/// Approximate screen colour.
fn to_rgb(space: Space, v: &[f32]) -> [u8; 3] {
    let at = |i: usize| v.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0);
    let byte = |x: f32| (x * 255.0).round() as u8;
    match space {
        Space::Gray => [byte(at(0)); 3],
        Space::Rgb => [byte(at(0)), byte(at(1)), byte(at(2))],
        Space::Cmyk => {
            let k = 1.0 - at(3);
            [byte((1.0 - at(0)) * k), byte((1.0 - at(1)) * k), byte((1.0 - at(2)) * k)]
        }
        Space::Unknown => [96; 3],
    }
}
