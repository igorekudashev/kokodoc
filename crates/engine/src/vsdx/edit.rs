//! Shape edits are applied to a new snapshot. Unchanged shapes and glyph arrays stay shared.
use super::{
    Font, Image, Scene, Shape,
    geometry::{ellipse, polygon},
    text::{Fonts, Label},
};
use crate::images::PictureSource;
use kokodoc_mupdf::{Drawing, Error, Matrix, Point, Rect, Result};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Process,
    Decision,
    Terminator,
    Ellipse,
    Data,
    Text,
    Arrow,
    Line,
    Picture,
}

#[derive(Clone, Debug)]
pub enum Change {
    Add { kind: Kind, at: Point, text: String },
    Connect { start: Point, end: Point, targets: [Option<u32>; 2], arrow: bool },
    Label { id: u32, text: String },
    Font { id: u32, font: Font },
    Align { id: u32, align: u8 },
    Paint { id: u32, fill: bool, color: u32 },
    Move { id: u32, delta: Point },
    Resize { id: u32, frame: Rect },
    Rotate { id: u32 },
    Endpoint { id: u32, end: usize, at: Point, target: Option<u32> },
    Delete(u32),
    Picture { replace: Option<u32>, source: PictureSource, at: Point },
}
impl Shape {
    fn new(id: u32, kind: Kind, at: Point, height: f32, text: String) -> Self {
        let (w, h) = match kind {
            Kind::Decision => (126., 88.),
            Kind::Ellipse => (86., 60.),
            Kind::Terminator => (116., 42.),
            Kind::Text => (160., 30.),
            _ => (128., 56.),
        };
        let center = Point::new(w / 2., h / 2.);
        let plain = matches!(kind, Kind::Picture | Kind::Text);
        let mut shape = Self {
            id,
            root: id,
            kind: Some(kind),
            group: false,
            size: Point::new(w, h),
            pin: Point::new(at.x, height - at.y),
            local_pin: center,
            angle: 0.,
            flip: Point::new(1., 1.),
            parent: Matrix::new(1., 0., 0., -1., 0., height),
            line: if plain { 0 } else { 0xff2866a5 },
            fill: if plain { 0 } else { 0xffe6f2ff },
            weight: 1.25,
            dashed: false,
            bounds: Rect::EMPTY,
            arrows: [false, kind == Kind::Arrow],
            ends: [None; 2],
            route: Vec::new(),
            paths: Vec::new(),
            image: None,
            label: Label {
                text,
                center,
                size: Point::new(w, h),
                margins: [3.; 4],
                align: 1,
                vertical: 1,
                spacing: -1.2,
                ..Default::default()
            },
            layout: Arc::default(),
        };
        let (x, y) = (w * 0.5, h * 0.5);
        let v = Point::new;
        let points = match kind {
            Kind::Decision => {
                shape.label.size = v(w * 0.69, h * 0.64);
                vec![v(x, 0.), v(w, y), v(x, h), v(0., y), v(x, 0.)]
            }
            Kind::Data => vec![v(0., 0.), v(w - 16., 0.), v(w, h), v(16., h), v(0., 0.)],
            Kind::Ellipse => ellipse(center, v(x, 0.), v(0., y)),
            Kind::Terminator => {
                let mut pts = vec![v(y, 0.), v(w - y, 0.)];
                super::geometry::arc(&mut pts, v(w, y), v(w - y, h), 0., 1.);
                pts.push(v(y, h));
                super::geometry::arc(&mut pts, v(0., y), v(y, 0.), 0., 1.);
                pts
            }
            _ => vec![v(0., 0.), v(w, 0.), v(w, h), v(0., h), v(0., 0.)],
        };
        shape.paths.push(polygon(points));
        shape
    }

    fn set_route(&mut self, route: Vec<Point>) {
        let first = route[0];
        let last = *route.last().unwrap();
        let mid = Point::new((first.x + last.x) * 0.5, (first.y + last.y) * 0.5);
        let old = self.transform().apply(self.label.center);
        let center = if self.is_line() {
            let a = self.route[0];
            let b = *self.route.last().unwrap();
            Point::new(old.x + mid.x - (a.x + b.x) * 0.5, old.y + mid.y - (a.y + b.y) * 0.5)
        } else {
            mid
        };
        self.angle = 0.;
        self.flip = Point::new(1., 1.);
        self.size = Point::new(last.x - first.x, first.y - last.y);
        self.local_pin = Point::new(self.size.x * 0.5, self.size.y * 0.5);
        self.pin = Point::new(mid.x, self.parent.f - mid.y);
        self.label.center = Point::new(center.x - first.x, first.y - center.y);
        self.route = route;
    }
    fn endpoint(&mut self, end: usize, at: Point) {
        let mut route = self.route.clone();
        Self::place_end(&mut route, end, at);
        self.set_route(route);
    }

    pub fn connected_route(&self, scene: &Scene, id: u32, map: Matrix) -> Vec<Point> {
        let mut route = self.route.clone();
        for (end, target) in scene.targets(self).into_iter().enumerate() {
            if target == Some(id) {
                let p = self.route[if end == 0 { 0 } else { self.route.len() - 1 }];
                Self::place_end(&mut route, end, map.apply(p));
            }
        }
        route
    }

    fn place_end(route: &mut [Point], end: usize, at: Point) {
        let n = route.len();
        let (i, j) = if end == 0 { (0, 1) } else { (n - 1, n - 2) };
        if n > 2 {
            if (route[i].x - route[j].x).abs() < 0.01 {
                route[j].x = at.x;
            } else if (route[i].y - route[j].y).abs() < 0.01 {
                route[j].y = at.y;
            }
        }
        route[i] = at;
    }
    fn resize(&mut self, r: Rect) {
        let (x, y) = (r.width() / self.size.x, r.height() / self.size.y);
        let scale = |p: Point| Point::new(p.x * x, p.y * y);
        self.size = scale(self.size);
        self.local_pin = scale(self.local_pin);
        self.label.center = scale(self.label.center);
        self.label.size = scale(self.label.size);
        for path in &mut self.paths {
            for p in &mut path.points {
                *p = scale(*p);
            }
        }
        let old = self.frame();
        self.pin.x += r.x0 - old.x0;
        self.pin.y -= r.y0 - old.y0;
    }
}

fn picture(source: PictureSource) -> Result<(Image, Point)> {
    let bad = || Error::new("unsupported Visio picture");
    let bytes = match source {
        PictureSource::File(path) => Arc::new(std::fs::read(path).map_err(|_| bad())?),
        PictureSource::Data(data) => data,
        PictureSource::Pixels { width, height, rgba } => {
            let mut data = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut data, width, height);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder.write_header().map_err(|_| bad())?.write_image_data(&rgba).map_err(|_| bad())?;
            }
            Arc::new(data)
        }
    };
    let ext = if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8") {
        "jpg"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(b"GIF") {
        "gif"
    } else {
        return Err(bad());
    };
    let [w, h] = Drawing::new()?.image(&Matrix::IDENTITY, &bytes).map_err(|_| bad())?;
    if w == 0 || h == 0 {
        return Err(bad());
    }
    let scale = (320. / w.max(h) as f32).min(0.75);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    Ok((
        Image { data: bytes, added: Some(format!("kokodoc{stamp}.{ext}")) },
        Point::new(w as f32 * scale, h as f32 * scale),
    ))
}

impl Scene {
    pub(super) fn changed(&self, change: Change, next_id: u32, fonts: &mut Fonts) -> Result<(Self, Option<u32>)> {
        let mut items = self.shapes.clone();
        let bad = || Error::new("invalid Visio shape edit");
        if next_id == u32::MAX
            && matches!(change, Change::Add { .. } | Change::Connect { .. } | Change::Picture { replace: None, .. })
        {
            return Err(bad());
        }
        let mut add = None;
        let mut update = Vec::new();
        let find = |id: u32| self.by_id.get(&id).copied().ok_or_else(bad);
        match change {
            Change::Add { kind, at, text } => {
                if matches!(kind, Kind::Line | Kind::Arrow | Kind::Picture) {
                    return Err(bad());
                }
                add = Some(Shape::new(next_id, kind, at, self.height, text));
            }
            Change::Connect { start, end, targets, arrow } => {
                for &id in targets.iter().flatten() {
                    find(id)?;
                }
                let kind = if arrow { Kind::Arrow } else { Kind::Line };
                let mut s = Shape::new(next_id, kind, start, self.height, String::new());
                s.ends = targets;
                s.label.background = 0xffffffff;
                s.set_route(vec![start, end]);
                add = Some(s);
            }
            Change::Delete(id) => {
                if items[find(id)?].root != id {
                    return Err(bad());
                }
                items.retain(|s| s.root != id && (s.id != s.root || !self.targets(s).contains(&Some(id))));
            }
            Change::Picture { replace, source, at } => {
                let (image, size) = picture(source)?;
                if let Some(id) = replace {
                    let i = find(id)?;
                    if !items[i].picture() {
                        return Err(bad());
                    }
                    Arc::make_mut(&mut items[i]).image = Some(image);
                } else {
                    let mut s = Shape::new(next_id, Kind::Picture, at, self.height, String::new());
                    s.resize(Rect::new(at.x - size.x / 2., at.y - size.y / 2., at.x + size.x / 2., at.y + size.y / 2.));
                    s.image = Some(image);
                    add = Some(s);
                }
            }
            Change::Move { id, .. }
            | Change::Resize { id, .. }
            | Change::Rotate { id }
            | Change::Endpoint { id, .. }
            | Change::Align { id, .. }
            | Change::Font { id, .. }
            | Change::Label { id, .. }
            | Change::Paint { id, .. } => {
                let i = find(id)?;
                if items[i].root != id
                    && !matches!(
                        change,
                        Change::Label { .. } | Change::Font { .. } | Change::Align { .. } | Change::Paint { .. }
                    )
                {
                    return Err(bad());
                }
                let shape = Arc::make_mut(&mut items[i]);
                let before = shape.transform();
                let old_size = shape.size;
                let mut moved = false;
                match change {
                    Change::Label { text, .. } => {
                        if text.contains(|c: char| c < ' ' && !matches!(c, '\n' | '\r' | '\t')) {
                            return Err(bad());
                        }
                        shape.label.replace(text);
                    }
                    Change::Align { align, .. } if align <= 2 => shape.label.align = align,
                    Change::Font { font, .. } => {
                        shape.label.spans.clear();
                        shape.label.font = font;
                    }
                    Change::Paint { fill, color, .. } => {
                        if fill {
                            shape.fill = color
                        } else {
                            shape.line = color
                        }
                    }
                    Change::Endpoint { end, at, target, .. } if shape.is_line() && end <= 1 => {
                        if let Some(t) = target {
                            find(t)?;
                        }
                        shape.ends[end] = target;
                        shape.endpoint(end, at);
                    }
                    Change::Resize { frame, .. } if shape.can_resize() && frame.width() > 0. && frame.height() > 0. => {
                        shape.resize(frame);
                        moved = true;
                    }
                    Change::Rotate { .. } if !shape.is_line() && !shape.group => {
                        shape.angle = (shape.angle - std::f32::consts::FRAC_PI_2).rem_euclid(std::f32::consts::TAU);
                        if shape.angle.abs() < 0.00001 {
                            shape.angle = 0.;
                        }
                        moved = true;
                    }
                    Change::Move { delta, .. } => {
                        if shape.is_line() {
                            let route = shape.route.iter().map(|p| Point::new(p.x + delta.x, p.y + delta.y)).collect();
                            shape.ends = [None; 2];
                            shape.set_route(route);
                        } else {
                            shape.pin.x += delta.x;
                            shape.pin.y -= delta.y;
                            moved = true;
                        }
                    }
                    _ => return Err(bad()),
                }
                update.push(i);
                if moved {
                    let scale = if old_size == shape.size {
                        Matrix::IDENTITY
                    } else {
                        Matrix::scale(shape.size.x / old_size.x, shape.size.y / old_size.y)
                    };
                    let map = before.invert().ok_or_else(bad)?.then(&scale).then(&shape.transform());
                    for (j, s) in items.iter_mut().enumerate() {
                        if j == i {
                            continue;
                        }
                        if s.root == id {
                            let child = Arc::make_mut(s);
                            child.parent = child.parent.then(&map);
                            for p in &mut child.route {
                                *p = map.apply(*p);
                            }
                            update.push(j);
                        } else if s.is_line() && s.root == s.id && self.targets(s).contains(&Some(id)) {
                            let line = Arc::make_mut(s);
                            line.set_route(line.connected_route(self, id, map));
                            update.push(j);
                        }
                    }
                }
            }
        }
        let added = add.map(|s| {
            update.push(items.len());
            items.push(Arc::new(s));
            next_id
        });
        let mut group = None;
        for i in update {
            let s = Arc::make_mut(&mut items[i]);
            s.measure(fonts);
            if s.group || s.id != s.root {
                group = Some(s.root);
            }
        }
        if let Some(root) = group {
            let i = find(root)?;
            let bounds = items[i..].iter().take_while(|s| s.root == root).fold(Rect::EMPTY, |r, s| r.union(&s.bounds));
            Arc::make_mut(&mut items[i]).bounds = bounds;
        }
        Ok((Self::new(self.name.clone(), self.width, self.height, items), added))
    }
}
