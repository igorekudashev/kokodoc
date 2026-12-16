//! Flatten Visio geometry once, on the document thread.
use super::{Path, Shape};
use kokodoc_mupdf::{Point, Rect};
use std::f32::consts::TAU;

pub(super) fn ellipse(center: Point, u: Point, v: Point) -> Vec<Point> {
    let mut pts: Vec<_> = (0..64)
        .map(|i| {
            let (s, c) = (i as f32 * TAU / 64.).sin_cos();
            Point::new(center.x + u.x * c + v.x * s, center.y + u.y * c + v.y * s)
        })
        .collect();
    pts.push(pts[0]);
    pts
}

// Map the ellipse to a circle and choose the arc through the control point.
pub(super) fn arc(points: &mut Vec<Point>, middle: Point, end: Point, angle: f32, ratio: f32) {
    let Some(&start) = points.last() else {
        points.push(end);
        return;
    };
    let (s, c) = angle.sin_cos();
    let ratio = ratio.clamp(0.001, 1000.);
    let map = |p: Point| {
        let (x, y) = (p.x - start.x, p.y - start.y);
        Point::new(c * x + s * y, (-s * x + c * y) * ratio)
    };
    let (a, b) = (map(middle), map(end));
    let det = 2. * (a.x * b.y - b.x * a.y);
    if det.abs() > 0.0001 {
        let (l, r) = (a.x * a.x + a.y * a.y, b.x * b.x + b.y * b.y);
        let x = (b.y * l - a.y * r) / det;
        let y = (a.x * r - b.x * l) / det;
        let radius = x.hypot(y);
        let first = (-y).atan2(-x);
        let angle = |v: Point| ((v.y - y).atan2(v.x - x) - first).rem_euclid(TAU);
        let mut sweep = angle(b);
        if angle(a) > sweep {
            sweep -= TAU;
        }
        let count = (sweep.abs() * 10.).ceil() as usize;
        for i in 1..count {
            let (sn, cs) = (first + sweep * i as f32 / count as f32).sin_cos();
            let (dx, dy) = (x + radius * cs, (y + radius * sn) / ratio);
            points.push(Point::new(start.x + dx * c - dy * s, start.y + dx * s + dy * c));
        }
    }
    points.push(end);
}

pub(super) fn polygon(points: Vec<Point>) -> Path {
    Path { points, fill: true, line: true }
}

fn near(path: &[Point], p: Point, tolerance: f32) -> bool {
    path.windows(2).any(|pair| {
        let (a, b) = (pair[0], pair[1]);
        let (x, y) = (b.x - a.x, b.y - a.y);
        let t = (((p.x - a.x) * x + (p.y - a.y) * y) / (x * x + y * y).max(0.00001)).clamp(0., 1.);
        (p.x - a.x - t * x).hypot(p.y - a.y - t * y) <= tolerance
    })
}
fn inside(path: &[Point], p: Point) -> bool {
    let mut odd = false;
    for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            odd = !odd
        }
    }
    odd
}
impl Shape {
    pub(super) fn hit(&self, p: Point, tolerance: f32) -> bool {
        if !self.bounds.expand(tolerance).contains(p) {
            return false;
        }
        if self.layout.bounds.expand(1.).contains(p) {
            return true;
        }
        let tolerance = tolerance + self.weight * 0.5;
        if self.is_line() {
            return near(&self.route, p, tolerance);
        }
        if self.picture() || self.paths.is_empty() || self.line == 0 && self.fill == 0 {
            return self.frame().contains(p);
        }
        let Some(inv) = self.transform().invert() else { return false };
        let p = inv.apply(p);
        self.paths
            .iter()
            .any(|path| path.fill && self.fill != 0 && inside(&path.points, p) || near(&path.points, p, tolerance))
    }
    pub(super) fn measure(&mut self, fonts: &mut super::text::Fonts) {
        self.layout = std::sync::Arc::new(self.label.layout(self.transform(), self.id, fonts, None));
        let mut r = if self.is_line() { Rect::EMPTY } else { self.frame() };
        for p in &self.route {
            r.include(*p);
        }
        for path in self.world_paths() {
            for p in path {
                r.include(p);
            }
        }
        self.bounds = r.union(&self.layout.bounds).expand(self.weight + if self.is_line() { 8. } else { 0. });
    }
}
