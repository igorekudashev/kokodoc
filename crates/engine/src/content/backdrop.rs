//! Some diagram exporters store a block as a soft-masked shadow followed by a tagged solid shape.
//! A drag on that image must also move its face, but never the caption or the next object.

use std::io::Write;
use std::ops::Range;

use kokodoc_mupdf::{Matrix, Point, Rect};

use super::lexer::{Lexer, Op, Operand};

#[derive(Clone, Debug)]
pub(super) struct Backdrop {
    /// Transform in effect after the shadow's Q.
    pub parent: Matrix,
    /// The two paths, excluding their painting operators and all graphics state.
    paths: [Range<usize>; 2],
    paint_ends: [usize; 2],
    shape: Shape,
    /// Reproduce the original graphics state when drawing the lifted block alone.
    pub preview: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Rect(Rect),
    Polygon(Vec<Point>),
}

impl Shape {
    fn bounds(&self) -> Rect {
        match self {
            Self::Rect(rect) => *rect,
            Self::Polygon(vertices) => {
                let mut bounds = Rect::EMPTY;
                for &point in vertices {
                    bounds.include(point);
                }
                bounds
            }
        }
    }

    fn transformed(&self, m: &Matrix) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Rect(rect) => {
                // The UI can rotate pictures by a quarter turn, resize and translate them.
                let r = m.apply_rect(rect);
                let _ = write!(out, "{} {} {} {} re", r.x0, r.y0, r.width(), r.height());
            }
            Self::Polygon(vertices) => {
                for (i, &point) in vertices.iter().enumerate() {
                    let p = m.apply(point);
                    let op = if i == 0 { 'm' } else { 'l' };
                    let _ = write!(out, "{} {} {op} ", p.x, p.y);
                }
                out.push(b'h');
            }
        }
        out
    }
}

impl Backdrop {
    /// Called only for a soft-masked image that is the sole painting in its graphics block.
    pub fn find(data: &[u8], after: usize, shadow: Matrix, parent: Matrix) -> Option<Self> {
        // Bound both bytes and commands examined, including for a damaged file.
        let tail = data.get(after..)?;
        let tail = &tail[..tail.len().min(1024)];
        let mut lexer = Lexer::new(tail);
        let mut args = Vec::new();
        let (Op::Restore, _) = lexer.next_op(&mut args)? else { return None };
        let (Op::EndMarked, _) = lexer.next_op(&mut args)? else { return None };
        let (Op::BeginMarked, tag) = lexer.next_op(&mut args)? else { return None };
        if !matches!(&args[..], [Operand::Name(name), Operand::Other] if name == "P") {
            return None;
        }
        let mut shape = None;
        let mut paths = [0..0, 0..0];
        let mut paint_ends = [0; 2];
        let mut count = 0;
        for _ in 0..24 {
            let (op, range) = lexer.next_op(&mut args)?;
            if op == Op::EndMarked && count == 2 {
                let shape: Shape = shape?;
                let face = shape.bounds();
                // The shadow protrudes on all four sides. Reject a photo with a small label on top.
                let local = shadow.then(&parent.invert()?);
                if !axis_aligned(&local) || face.is_empty() {
                    return None;
                }
                let outer = local.apply_rect(&Rect::new(0.0, 0.0, 1.0, 1.0));
                if !(outer.x0 < face.x0
                    && outer.y0 < face.y0
                    && face.x1 < outer.x1
                    && face.y1 < outer.y1
                    && face.width() >= 0.65 * outer.width()
                    && face.height() >= 0.65 * outer.height())
                {
                    return None;
                }
                let preview = tail[tag.end..range.start].to_vec();
                return Some(Self { parent, paths, paint_ends, shape, preview });
            }
            if count == 2 {
                return None;
            }
            let start = range.start;
            let (new, end) = match op {
                Op::Rect => {
                    let [Operand::Number(x), Operand::Number(y), Operand::Number(w), Operand::Number(h)] = &args[..]
                    else {
                        return None;
                    };
                    (Shape::Rect(Rect::new(*x as f32, *y as f32, (x + w) as f32, (y + h) as f32)), range.end)
                }
                Op::MoveTo => {
                    let point = |args: &[Operand]| match args {
                        [Operand::Number(x), Operand::Number(y)] => Some(Point::new(*x as f32, *y as f32)),
                        _ => None,
                    };
                    let mut points = vec![point(&args)?];
                    let end = loop {
                        match lexer.next_op(&mut args)? {
                            (Op::LineTo, _) if points.len() < 5 => points.push(point(&args)?),
                            (Op::ClosePath, r) if points.len() == 5 && points.first() == points.last() => break r.end,
                            _ => return None,
                        }
                    };
                    (Shape::Polygon(points), end)
                }
                Op::Gray(_) | Op::Rgb(_) | Op::Cmyk(_) | Op::ExtGState | Op::LineWidth => continue,
                Op::Other if matches!(tail[range.end - 1], b'j' | b'J' | b'M') && args.len() == 1 => continue,
                _ => return None,
            };
            let (Op::Paint, paint) = lexer.next_op(&mut args)? else { return None };
            match (count, &tail[paint.clone()]) {
                (0, b"f" | b"f*" | b"F") => shape = Some(new),
                (1, b"S") if shape.as_ref() == Some(&new) => {}
                _ => return None,
            }
            paths[count] = after + start..after + end;
            paint_ends[count] = after + paint.end;
            count += 1;
        }
        None
    }

    /// Keep the colour and stroke operators in force for anything drawn later on the page.
    pub fn move_with(&self, edits: &mut Vec<(Range<usize>, Vec<u8>)>, movement: &Matrix) {
        let path = self.shape.transformed(movement);
        for range in &self.paths {
            edits.push((range.clone(), path.clone()));
        }
    }

    pub fn remove(&self, edits: &mut Vec<(Range<usize>, Vec<u8>)>) {
        for (path, end) in self.paths.iter().zip(self.paint_ends) {
            edits.push((path.start..end, Vec::new()));
        }
    }
}

fn axis_aligned(m: &Matrix) -> bool {
    (m.b.abs() < 1e-5 && m.c.abs() < 1e-5) || (m.a.abs() < 1e-5 && m.d.abs() < 1e-5)
}
