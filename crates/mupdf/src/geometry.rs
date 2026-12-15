//! Points, rectangles and matrices with the same memory layout as MuPDF's `fz_*` types.

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    /// Neutral element of [`Rect::union`].
    pub const EMPTY: Rect = Rect { x0: f32::INFINITY, y0: f32::INFINITY, x1: f32::NEG_INFINITY, y1: f32::NEG_INFINITY };

    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn is_empty(&self) -> bool {
        !(self.x0 < self.x1 && self.y0 < self.y1)
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }
    pub fn union(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        Rect::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1))
    }
    pub fn include(&mut self, p: Point) {
        *self = self.union(&Rect::new(p.x, p.y, p.x, p.y));
    }
    pub fn expand(&self, by: f32) -> Rect {
        Rect::new(self.x0 - by, self.y0 - by, self.x1 + by, self.y1 + by)
    }
    pub fn center(&self) -> Point {
        Point::new((self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0)
    }
}

/// Corners of a possibly rotated box.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Quad {
    pub ul: Point,
    pub ur: Point,
    pub ll: Point,
    pub lr: Point,
}

impl Quad {
    pub fn from_rect(r: &Rect) -> Self {
        Self {
            ul: Point::new(r.x0, r.y0),
            ur: Point::new(r.x1, r.y0),
            ll: Point::new(r.x0, r.y1),
            lr: Point::new(r.x1, r.y1),
        }
    }
    pub fn bounds(&self) -> Rect {
        let mut r = Rect::EMPTY;
        for p in self.corners() {
            r.include(p);
        }
        r
    }
    /// Corners in drawing order.
    pub fn corners(&self) -> [Point; 4] {
        [self.ul, self.ur, self.lr, self.ll]
    }
    pub fn transform(&self, m: &Matrix) -> Quad {
        Quad { ul: m.apply(self.ul), ur: m.apply(self.ur), ll: m.apply(self.ll), lr: m.apply(self.lr) }
    }
    pub fn contains(&self, p: Point) -> bool {
        let c = self.corners();
        let mut sign = 0.0f32;
        for i in 0..4 {
            let (a, b) = (c[i], c[(i + 1) % 4]);
            let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
            if cross != 0.0 {
                if sign != 0.0 && cross.signum() != sign {
                    return false;
                }
                sign = cross.signum();
            }
        }
        true
    }
}

/// Affine transform `[a b c d e f]` in the PDF convention (row vectors: `p' = p * M`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl Default for Matrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix {
    pub const IDENTITY: Matrix = Matrix::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

    pub const fn new(a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> Self {
        Self { a, b, c, d, e, f }
    }
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }
    /// `self` applied first, then `next`: the PDF product `self × next`.
    pub fn then(&self, next: &Matrix) -> Matrix {
        let (l, r) = (self, next);
        Matrix::new(
            l.a * r.a + l.b * r.c,
            l.a * r.b + l.b * r.d,
            l.c * r.a + l.d * r.c,
            l.c * r.b + l.d * r.d,
            l.e * r.a + l.f * r.c + r.e,
            l.e * r.b + l.f * r.d + r.f,
        )
    }
    pub fn apply(&self, p: Point) -> Point {
        Point::new(p.x * self.a + p.y * self.c + self.e, p.x * self.b + p.y * self.d + self.f)
    }
    /// Transforms a direction: translation is ignored.
    pub fn apply_vector(&self, p: Point) -> Point {
        Point::new(p.x * self.a + p.y * self.c, p.x * self.b + p.y * self.d)
    }
    pub fn apply_rect(&self, r: &Rect) -> Rect {
        Quad::from_rect(r).transform(self).bounds()
    }
    pub fn det(&self) -> f32 {
        self.a * self.d - self.b * self.c
    }
    /// `None` for a degenerate matrix.
    pub fn invert(&self) -> Option<Matrix> {
        // f64 keeps the round trip precise for pages with large coordinates.
        let (a, b, c, d, e, f) =
            (self.a as f64, self.b as f64, self.c as f64, self.d as f64, self.e as f64, self.f as f64);
        let det = a * d - b * c;
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        Some(Matrix::new(
            (d / det) as f32,
            (-b / det) as f32,
            (-c / det) as f32,
            (a / det) as f32,
            ((c * f - d * e) / det) as f32,
            ((b * e - a * f) / det) as f32,
        ))
    }
    /// Mean scale factor.
    pub fn expansion(&self) -> f32 {
        self.det().abs().sqrt()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_undoes_transform() {
        let m = Matrix::new(0.0, 2.0, -3.0, 0.5, 100.0, -40.0);
        let p = Point::new(12.5, 7.25);
        let q = m.invert().unwrap().apply(m.apply(p));
        assert!((p.x - q.x).abs() < 1e-4 && (p.y - q.y).abs() < 1e-4);
        assert!(Matrix::new(1.0, 2.0, 2.0, 4.0, 0.0, 0.0).invert().is_none());
    }

    #[test]
    fn then_applies_left_matrix_first() {
        let m = Matrix::scale(2.0, 2.0).then(&Matrix::translate(10.0, 0.0));
        assert_eq!(m.apply(Point::new(1.0, 1.0)), Point::new(12.0, 2.0));
    }

    #[test]
    fn quad_hit_test_handles_rotation() {
        let q = Quad::from_rect(&Rect::new(0.0, 0.0, 10.0, 2.0)).transform(&Matrix::new(0.0, 1.0, -1.0, 0.0, 0.0, 0.0));
        assert!(q.contains(Point::new(-1.0, 5.0)));
        assert!(!q.contains(Point::new(1.0, 5.0)));
    }
}
