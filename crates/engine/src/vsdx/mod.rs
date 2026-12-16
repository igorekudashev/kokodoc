//! Native Visio diagrams. XML and ZIP belong to the document worker. Only immutable geometry,
//! glyphs and spatial indices are shared with the interface and the renderer.
mod actor;
mod edit;
mod geometry;
mod package;
mod read;
mod text;
mod write;

use crate::session::PageDetails;
use kokodoc_mupdf::{DisplayList, Drawing, Matrix, Point, Rect, Result};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

pub(crate) use actor::{Diagrams, run};
pub use edit::{Change, Kind};
pub use package::is_vsdx;
use text::{Label, Layout};

#[derive(Clone, Debug, PartialEq)]
pub struct Font {
    pub name: String,
    pub size: f32,
    pub color: u32,
    pub bold: bool,
    pub italic: bool,
}
impl Default for Font {
    fn default() -> Self {
        Self { name: "Calibri".into(), size: 11., color: 0xff162738, bold: false, italic: false }
    }
}

#[derive(Clone)]
struct Path {
    points: Vec<Point>,
    fill: bool,
    line: bool,
}
#[derive(Clone)]
struct Image {
    data: Arc<Vec<u8>>,
    // Newly supplied images have a unique name, also used to generate a relationship.
    added: Option<String>,
}

#[derive(Clone)]
pub struct Shape {
    pub id: u32,
    pub root: u32,
    pub bounds: Rect,
    pub fill: u32,
    pub line: u32,
    pub weight: f32,
    pub angle: f32,
    pub group: bool,
    dashed: bool,
    pub arrows: [bool; 2],
    // Shape coordinates in points, y up. Parent maps to the page (y down).
    pub size: Point,
    pin: Point,
    local_pin: Point,
    flip: Point,
    parent: Matrix,
    paths: Vec<Path>,
    label: Label,
    layout: Arc<Layout>,
    image: Option<Image>,
    // Actual route in page coordinates. Each end can be glued to a shape.
    pub route: Vec<Point>,
    pub ends: [Option<u32>; 2],
    pub kind: Option<Kind>,
}

impl Shape {
    pub fn text(&self) -> &str {
        &self.label.text
    }
    pub fn font(&self) -> &Font {
        &self.label.font
    }
    pub fn text_layout(&self) -> &kokodoc_mupdf::PageText {
        &self.layout.text
    }
    pub fn alignment(&self) -> u8 {
        self.label.align
    }
    pub fn text_bounds(&self) -> Rect {
        self.layout.bounds
    }
    pub fn picture(&self) -> bool {
        self.image.is_some()
    }
    pub fn is_line(&self) -> bool {
        !self.route.is_empty()
    }
    pub fn can_resize(&self) -> bool {
        !self.group
            && !self.is_line()
            && self.root == self.id
            && self.size.x > 0.
            && self.size.y > 0.
            && self.angle.abs() < 0.0001
    }
    pub fn frame(&self) -> Rect {
        if self.is_line() {
            return self.bounds;
        }
        self.transform().apply_rect(&Rect::new(0., 0., self.size.x, self.size.y))
    }
    fn transform(&self) -> Matrix {
        Matrix::translate(-self.local_pin.x, -self.local_pin.y)
            .then(&Matrix::scale(self.flip.x, self.flip.y))
            .then(&rotate(self.angle))
            .then(&Matrix::translate(self.pin.x, self.pin.y))
            .then(&self.parent)
    }
    fn world_paths(&self) -> impl Iterator<Item = Vec<Point>> + '_ {
        let m = self.transform();
        self.paths.iter().map(move |p| p.points.iter().map(|&pt| m.apply(pt)).collect())
    }
    fn paint(&self, drawing: &mut Drawing, show_label: bool) -> Result<()> {
        if let Some(image) = &self.image {
            let matrix = Matrix::new(self.size.x, 0., 0., -self.size.y, 0., self.size.y).then(&self.transform());
            if drawing.image(&matrix, &image.data).is_err() {
                let corners = kokodoc_mupdf::Quad::from_rect(&self.frame()).corners();
                drawing.path(&corners, 0xffeeeeee, 0xffaaaaaa, 1., true)?;
                drawing.path(&[corners[0], corners[2]], 0, 0xffaaaaaa, 1., false)?;
            }
        } else if self.is_line() {
            drawing.path(&self.route, 0, self.line, self.weight, self.dashed)?;
            for (end, enabled) in self.arrows.iter().enumerate() {
                if *enabled && self.line != 0 {
                    let n = self.route.len();
                    let (p, q) =
                        if end == 0 { (self.route[0], self.route[1]) } else { (self.route[n - 1], self.route[n - 2]) };
                    let (dx, dy) = (q.x - p.x, q.y - p.y);
                    let length = dx.hypot(dy);
                    let k = (self.weight * 3. + 4.).min(length * 0.7) / length.max(0.001);
                    let side = |s: f32| Point::new(p.x + k * (dx + s * dy), p.y + k * (dy - s * dx));
                    drawing.path(&[p, side(0.38), side(-0.38), p], self.line, 0, 0., false)?;
                }
            }
        } else {
            for (path, points) in self.paths.iter().zip(self.world_paths()) {
                let fill = if path.fill { self.fill } else { 0 };
                let line = if path.line { self.line } else { 0 };
                if fill != 0 || line != 0 {
                    drawing.path(&points, fill, line, self.weight, self.dashed)?;
                }
            }
        }
        if show_label {
            self.layout.draw(drawing, self.label.background)?;
        }
        Ok(())
    }
}

fn rotate(angle: f32) -> Matrix {
    let (s, c) = angle.sin_cos();
    Matrix::new(c, s, -s, c, 0., 0.)
}

pub struct Scene {
    pub name: String,
    pub width: f32,
    pub height: f32,
    pub shapes: Vec<Arc<Shape>>,
    by_id: HashMap<u32, usize>,
    connections: HashMap<u32, Vec<usize>>,
    grid: HashMap<(i32, i32), Vec<usize>>,
    large: Vec<usize>,
    details: OnceLock<Arc<PageDetails>>,
}

const GRID: f32 = 256.;
fn cell(p: Point) -> (i32, i32) {
    ((p.x / GRID).floor() as i32, (p.y / GRID).floor() as i32)
}

impl Scene {
    fn new(name: String, width: f32, height: f32, shapes: Vec<Arc<Shape>>) -> Self {
        let mut scene = Self {
            name,
            width,
            height,
            by_id: shapes.iter().enumerate().map(|(i, s)| (s.id, i)).collect(),
            shapes,
            connections: HashMap::new(),
            grid: HashMap::new(),
            large: Vec::new(),
            details: OnceLock::new(),
        };
        for (i, shape) in scene.shapes.iter().enumerate() {
            if shape.is_line() && shape.id == shape.root {
                for id in scene.targets(shape).into_iter().flatten() {
                    let lines = scene.connections.entry(id).or_default();
                    if lines.last() != Some(&i) {
                        lines.push(i);
                    }
                }
            }
            let r = shape.bounds.expand(24.);
            let (x0, y0) = cell(Point::new(r.x0, r.y0));
            let (x1, y1) = cell(Point::new(r.x1, r.y1));
            if x1.abs_diff(x0) > 32 || y1.abs_diff(y0) > 32 {
                scene.large.push(i);
                continue;
            }
            for x in x0..=x1 {
                for y in y0..=y1 {
                    scene.grid.entry((x, y)).or_default().push(i);
                }
            }
        }
        scene
    }
    pub fn get(&self, id: u32) -> Option<Arc<Shape>> {
        Some(self.shapes[*self.by_id.get(&id)?].clone())
    }
    pub fn shape(&self, id: u32) -> Option<&Shape> {
        Some(&self.shapes[*self.by_id.get(&id)?])
    }

    // Keep the original child IDs for writing. The group is the unit of movement.
    fn targets(&self, line: &Shape) -> [Option<u32>; 2] {
        line.ends.map(|id| id.map(|id| self.shape(id).map_or(id, |s| s.root)))
    }
    pub fn connections(&self, id: u32) -> impl Iterator<Item = &Shape> {
        self.connections.get(&id).into_iter().flatten().map(|&i| self.shapes[i].as_ref())
    }

    pub fn hit(&self, p: Point, tolerance: f32) -> Option<&Shape> {
        let at = self.grid.get(&cell(p)).map(Vec::as_slice).unwrap_or_default();
        let hits = |&i: &usize| self.shapes[i].hit(p, tolerance.min(24.));
        let near = at.iter().rev().find(|i| hits(i));
        let big = self.large.iter().rev().find(|i| hits(i));
        let i = near.max(big)?;
        self.shape(self.shapes[*i].root)
    }

    /// The label inside a group may belong to a nested shape.
    pub fn label_at(&self, root: u32, at: Point) -> Option<&Shape> {
        let start = *self.by_id.get(&root)?;
        self.shapes[start..]
            .iter()
            .take_while(|s| s.root == root)
            .filter(|s| !s.picture() && s.text_bounds().contains(at))
            .last()
            .map(AsRef::as_ref)
    }
    pub(crate) fn details(&self) -> Arc<PageDetails> {
        self.details
            .get_or_init(|| {
                let mut d = PageDetails::default();
                for s in &self.shapes {
                    let base = d.text.chars.len();
                    d.text.chars.extend_from_slice(&s.layout.text.chars);
                    d.text.lines.extend(
                        s.layout.text.lines.iter().map(|l| kokodoc_mupdf::TextLine { first: l.first + base, ..*l }),
                    );
                }
                Arc::new(d)
            })
            .clone()
    }
    fn list(&self, layer: Option<(u32, bool)>) -> Result<DisplayList> {
        self.draw(layer, None)
    }
    fn draw(&self, layer: Option<(u32, bool)>, hide_label: Option<u32>) -> Result<DisplayList> {
        let mut drawing = Drawing::new()?;
        for s in &self.shapes {
            if layer.is_none_or(|(id, above)| {
                if above { s.root == id } else { s.root != id && !(s.is_line() && self.targets(s).contains(&Some(id))) }
            }) {
                s.paint(&mut drawing, hide_label != Some(s.id))?;
            }
        }
        drawing.finish(layer.is_some_and(|(_, above)| above))
    }
}
