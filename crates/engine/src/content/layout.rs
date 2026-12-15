//! Turns an edited line of text into a [`TextChange`].
//!
//! Characters that keep their look and position are not touched at all. The others are placed along the
//! old baseline: kept characters preserve their distance to the previous one, new characters use the
//! font's own widths.

use koko_mupdf::{Document, Matrix, Point, Rect, Result};

use super::edit::{Run, RunFont, RunGlyph, TextChange, placed_like};
use super::fonts::{FaceId, FontBook};
use super::lines::{Line, is_blank};
use super::model::*;

/// Look of a character: an existing glyph to imitate and what to change about it.
#[derive(Clone, Debug, PartialEq)]
pub struct CharStyle {
    /// Index into [`PageModel::glyphs`].
    pub like: usize,
    pub face: Option<FaceId>,
    /// Font size in page units.
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
}

impl CharStyle {
    pub fn like(glyph: usize) -> Self {
        Self { like: glyph, face: None, size: None, color: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewChar {
    pub c: char,
    /// Index into [`Line::chars`] when the character was there before.
    pub keep: Option<usize>,
    pub style: CharStyle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Default)]
pub struct LineChange {
    pub change: TextChange,
    /// Left edge of every new character and the end of the line, along the old baseline.
    pub edges: Vec<f32>,
    /// Characters that no installed font can show; they were left out.
    pub missing: Vec<char>,
    /// Installed fonts used because the original one lacks a character.
    pub substitutes: Vec<String>,
}

/// Builds the characters of an edited line from plain text: the common beginning and end keep their
/// glyphs, what is between them is new and looks like its left neighbour.
pub fn diff_line(line: &Line, text: &str) -> Vec<NewChar> {
    let new: Vec<char> = text.chars().collect();
    let old: Vec<char> = line.chars.iter().map(|c| c.c).collect();
    let prefix = new.iter().zip(&old).take_while(|(a, b)| a == b).count();
    let limit = new.len().min(old.len()) - prefix;
    let suffix = new.iter().rev().zip(old.iter().rev()).take(limit).take_while(|(a, b)| a == b).count();
    let style_at = |i: usize| CharStyle::like(glyph_near(line, i));
    (0..new.len())
        .map(|i| {
            let keep = if i < prefix {
                Some(i)
            } else if i >= new.len() - suffix {
                Some(i + old.len() - new.len())
            } else {
                None
            };
            NewChar { c: new[i], keep, style: style_at(keep.unwrap_or(prefix.max(1) - 1)) }
        })
        .collect()
}

/// Page glyph that gives the style at a character position; gaps take their left neighbour.
pub fn glyph_near(line: &Line, char_index: usize) -> usize {
    let upto = &line.chars[..(char_index + 1).min(line.chars.len())];
    let found = upto.iter().rev().chain(line.chars.iter()).find_map(|c| c.glyph);
    line.glyphs[found.unwrap_or(0)].glyph
}

/// Something placed on the baseline.
struct Cell {
    c: char,
    /// Index into [`Line::glyphs`] for a kept glyph.
    kept: Option<usize>,
    font: RunFont,
    code: u32,
    code_len: u8,
    /// Width for font size 1.
    unit_width: f32,
    /// Position and width in page units.
    x: f32,
    width: f32,
    dy: f32,
    /// Page glyph that provides everything not listed here.
    like: usize,
    size: f32,
    color: Option<[u8; 3]>,
    /// Looks exactly as before and can stay where it is if it does not move.
    unchanged: bool,
}

pub fn replace_line(
    doc: &Document,
    page: &PageModel,
    line: &Line,
    chars: &[NewChar],
    align: Align,
    fonts: &mut FontBook,
) -> Result<LineChange> {
    let mut result = LineChange::default();
    let typical_space = typical_space(line);
    let mut cells: Vec<Cell> = Vec::new();
    let mut pen = 0.0f32;
    // Original character number and right edge of the previous character, if it was kept.
    let mut previous: Option<(usize, f32)> = None;

    let mut i = 0;
    while i < chars.len() {
        let new = &chars[i];
        result.edges.push(pen);
        let base = Base::of(page, new.style.like);
        let ratio = new.style.size.map_or(1.0, |s| s / base.page_size);

        if let Some(k) = new.keep
            && let Some(old) = line.chars.get(k)
        {
            // Distance to the previous character stays the same.
            let start = match previous {
                Some((p, end)) if p + 1 == k => pen + (old.x0 - end),
                None if cells.is_empty() && i == 0 => old.x0.min(0.0),
                _ => pen,
            };
            match old.glyph {
                None => {
                    pen = start + (old.x1 - old.x0);
                    previous = Some((k, old.x1));
                    i += 1;
                    continue;
                }
                // A ligature survives only as a whole.
                Some(g) if new.style.face.is_none() && whole_ligature(line, chars, i) => {
                    let glyph = &line.glyphs[g];
                    let placed = &page.glyphs[glyph.glyph];
                    let state = &page.show_of(glyph.glyph).state;
                    let width = glyph.width * ratio;
                    let parts = usize::from(old.part.1);
                    *result.edges.last_mut().unwrap() = start;
                    for part in 1..parts {
                        result.edges.push(start + width * part as f32 / parts as f32);
                    }
                    cells.push(Cell {
                        c: new.c,
                        kept: Some(g),
                        font: RunFont::Page(state.font.unwrap_or(0), state.font_name.clone()),
                        code: placed.glyph.code,
                        code_len: placed.glyph.code_len,
                        unit_width: placed.glyph.width,
                        x: start,
                        width,
                        dy: glyph.dy,
                        like: glyph.glyph,
                        size: state.size * ratio,
                        color: new.style.color,
                        unchanged: ratio == 1.0 && new.style.color.is_none(),
                    });
                    // A space in justified text is wider than its glyph: keep the whole distance.
                    let end = match line.chars.get(k + parts) {
                        Some(next) if old.c.is_whitespace() => next.x0,
                        _ => glyph.x + glyph.width,
                    };
                    pen = start + (end - glyph.x) * ratio;
                    previous = Some((k + parts - 1, end));
                    i += parts;
                    continue;
                }
                _ => {}
            }
        }

        previous = None;
        i += 1;
        let entry = base.font(page);
        let found = match (new.style.face, entry) {
            (Some(face), _) => fonts.face_glyph(face, new.c).map(|(gid, w)| (RunFont::System(face), gid, 2, w)),
            (None, Some((font, name))) if !name.is_empty() => fonts
                .page_glyph(doc, page, font, new.c)
                .map(|g| (RunFont::Page(font, name), g.code, g.code_len, g.width)),
            _ => None,
        };
        let spacing = base.char_space * ratio;
        if new.c.is_whitespace() && (found.is_none() || typical_space.is_some()) {
            // Spaces follow the rhythm of the line, which may be stretched to fill the column.
            let width = typical_space.map_or(0.25 * base.page_size * base.stretch * ratio, |w| w * ratio);
            if let Some((font, code, code_len, unit_width)) = found {
                cells.push(base.cell(font, code, code_len, unit_width, pen, width, ratio, new));
            }
            pen += width;
            continue;
        }
        let found = found.or_else(|| {
            let font = &page.fonts[entry_index(page, new.style.like)?];
            let face = fonts.similar_face(font, new.c)?;
            let (gid, width) = fonts.face_glyph(face, new.c)?;
            let name = &koko_mupdf::sysfont::system_fonts().faces()[face].full_name;
            if !result.substitutes.contains(name) {
                result.substitutes.push(name.clone());
            }
            Some((RunFont::System(face), gid, 2, width))
        });
        let Some((font, code, code_len, unit_width)) = found else {
            result.missing.push(new.c);
            continue;
        };
        let width = unit_width * base.page_size * base.stretch * ratio;
        cells.push(base.cell(font, code, code_len, unit_width, pen, width, ratio, new));
        pen += width + spacing;
    }
    result.edges.push(pen);

    // Keep the right edge or the middle where they were.
    let shift = match align {
        Align::Left => 0.0,
        Align::Center => (line.width() - pen) / 2.0,
        Align::Right => line.width() - pen,
    };
    if shift.abs() > 1e-3 {
        cells.iter_mut().for_each(|c| c.x += shift);
        result.edges.iter_mut().for_each(|e| *e += shift);
    }

    // Glyphs that look the same at the same place stay untouched in the content stream.
    let tolerance = 0.002 * line.size;
    let mut stays = vec![false; line.glyphs.len()];
    cells.retain(|c| {
        let same = c.unchanged && c.kept.is_some_and(|g| (line.glyphs[g].x - c.x).abs() < tolerance);
        if let Some(g) = c.kept.filter(|_| same) {
            stays[g] = true;
        }
        !same
    });

    let change = &mut result.change;
    change.scope = line.scope;
    for (g, glyph) in line.glyphs.iter().enumerate() {
        if !stays[g] {
            change.remove.push(glyph.glyph);
            change.remove.extend(&glyph.shadows);
        }
    }
    // Invisible spaces to the right would end up between the letters of a longer line.
    let (old_end, new_end) = (line.width(), result.edges.last().copied().unwrap_or(0.0));
    if new_end > old_end {
        let own: std::collections::HashSet<usize> = line.glyphs.iter().map(|g| g.glyph).collect();
        for (index, glyph) in page.glyphs.iter().enumerate() {
            let at = line.to_local(glyph.origin);
            if at.y.abs() < 0.2 * line.size
                && at.x > old_end - 0.1 * line.size
                && at.x < new_end
                && page.shows[glyph.show].scope == line.scope
                && !own.contains(&index)
                && is_blank(page, index)
            {
                change.remove.push(index);
            }
        }
    }
    // The new text takes the place of the first removed glyph in the drawing order.
    let first_removed = change.remove.iter().map(|&g| page.glyphs[g].show).min();
    change.at = first_removed.unwrap_or_else(|| page.glyphs[line.glyphs.last().unwrap().glyph].show);
    change.bounds = Rect::EMPTY;
    for cell in &cells {
        let quad = line.quad(cell.x, cell.x + cell.width);
        change.bounds = change.bounds.union(&quad.bounds());
    }
    change.runs = build_runs(page, line, &cells);
    Ok(result)
}

/// Every part of the ligature at `chars[i]` is still there, in order and with one style.
fn whole_ligature(line: &Line, chars: &[NewChar], i: usize) -> bool {
    let first = &chars[i];
    let Some(k) = first.keep else { return false };
    let (part, count) = line.chars[k].part;
    part == 0
        && (1..usize::from(count)).all(|n| {
            chars.get(i + n).is_some_and(|c| {
                c.keep == Some(k + n)
                    && c.style.size == first.style.size
                    && c.style.color == first.style.color
                    && c.style.face.is_none()
            })
        })
}

/// Median width of the spaces in a line.
fn typical_space(line: &Line) -> Option<f32> {
    let mut widths: Vec<f32> = line
        .chars
        .windows(3)
        .filter(|w| w[1].c == ' ' && w[0].c != ' ' && w[2].c != ' ')
        .map(|w| w[2].x0 - w[0].x1)
        .filter(|w| *w > 0.0)
        .collect();
    widths.sort_by(f32::total_cmp);
    widths.get(widths.len() / 2).copied()
}

fn entry_index(page: &PageModel, glyph: usize) -> Option<usize> {
    page.show_of(glyph).state.font
}

/// Measurements of the glyph whose look is imitated.
struct Base<'a> {
    state: &'a TextState,
    /// Font size in page units and horizontal stretching relative to it.
    page_size: f32,
    stretch: f32,
    /// Character spacing in page units.
    char_space: f32,
}

impl<'a> Base<'a> {
    fn of(page: &'a PageModel, glyph: usize) -> Self {
        let show = page.show_of(glyph);
        let state = &show.state;
        let along = show.glyph_matrix(0.0).apply_vector(Point::new(1.0, 0.0));
        let along = along.x.hypot(along.y);
        let page_size = show.glyph_matrix(0.0).det().abs() / along;
        let unit = along / (state.size * state.horizontal_scale);
        Self {
            state,
            page_size,
            stretch: along / page_size,
            char_space: state.char_space * state.horizontal_scale * unit,
        }
    }

    fn font(&self, page: &PageModel) -> Option<(usize, std::sync::Arc<str>)> {
        self.state.font.filter(|&f| !page.fonts[f].info.type3).map(|f| (f, self.state.font_name.clone()))
    }

    #[allow(clippy::too_many_arguments)]
    fn cell(
        &self,
        font: RunFont,
        code: u32,
        code_len: u8,
        unit_width: f32,
        x: f32,
        width: f32,
        ratio: f32,
        new: &NewChar,
    ) -> Cell {
        Cell {
            c: new.c,
            kept: None,
            font,
            code,
            code_len,
            unit_width,
            x,
            width,
            dy: 0.0,
            like: new.style.like,
            size: self.state.size * ratio,
            color: new.style.color,
            unchanged: false,
        }
    }
}

fn build_runs(page: &PageModel, line: &Line, cells: &[Cell]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    // Copies that make text look bold move together with their glyph: they form extra layers.
    let layers = cells.iter().filter_map(|c| c.kept).map(|g| line.glyphs[g].shadows.len()).max().unwrap_or(0);
    for layer in 0..=layers {
        let mut open = false;
        for cell in cells {
            let (mut x, mut dy, mut like) = (cell.x, cell.dy, cell.like);
            if layer > 0 {
                let shadow = cell.kept.and_then(|g| line.glyphs[g].shadows.get(layer - 1).map(|&s| (g, s)));
                let Some((g, shadow)) = shadow else {
                    open = false;
                    continue;
                };
                let offset = line.to_local(page.glyphs[shadow].origin);
                x += offset.x - line.glyphs[g].x;
                dy = offset.y;
                like = shadow;
            }
            let show = page.show_of(like);
            let state = &show.state;
            let (fill, stroke) = match cell.color {
                Some(rgb) => (rgb_color(rgb, false), rgb_color(rgb, true)),
                None => (state.fill.clone(), state.stroke.clone()),
            };
            let matrix = placed_like(show, line.at(0.0, dy));
            let scale = matrix.a.hypot(matrix.b);
            let glyph =
                RunGlyph { c: cell.c, code: cell.code, code_len: cell.code_len, x: x / scale, width: cell.unit_width };
            let run = Run {
                font: cell.font.clone(),
                size: cell.size,
                horizontal_scale: state.horizontal_scale,
                render_mode: state.render_mode,
                fill,
                stroke,
                matrix,
                glyphs: vec![glyph],
            };
            match runs.last_mut() {
                Some(last) if open && same_look(last, &run) => last.glyphs.push(glyph),
                _ => runs.push(run),
            }
            open = true;
        }
    }
    runs
}

fn same_look(a: &Run, b: &Run) -> bool {
    let close = |x: &Matrix, y: &Matrix| {
        [(x.a, y.a), (x.b, y.b), (x.c, y.c), (x.d, y.d), (x.e, y.e), (x.f, y.f)]
            .iter()
            .all(|(x, y)| (x - y).abs() < 1e-3)
    };
    a.font == b.font
        && a.size == b.size
        && a.horizontal_scale == b.horizontal_scale
        && a.render_mode == b.render_mode
        && a.fill == b.fill
        && a.stroke == b.stroke
        && a.glyphs[0].code_len == b.glyphs[0].code_len
        && close(&a.matrix, &b.matrix)
}

pub fn rgb_color(rgb: [u8; 3], stroke: bool) -> Color {
    let v = |i: usize| f32::from(rgb[i]) / 255.0;
    let code = format!("{:.3} {:.3} {:.3} {}", v(0), v(1), v(2), if stroke { "RG" } else { "rg" });
    Color { code: code.into_bytes().into(), rgb }
}
