//! Pictures of pages on the graphics card.
//!
//! The cache decides which rectangles of a page have to be drawn, keeps finished ones as textures, and
//! paints the best that is available: until a sharp picture is ready, an older one is stretched.
//!
//! While something on a large page is being changed, the page consists of two sheets (see [`Layers`]): the page
//! without the thing, and the thing alone. Moving it costs nothing, because the graphics card does it ([`Lift`]).

use std::collections::HashMap;
use std::collections::VecDeque;

use eframe::egui::{
    self, Color32, ColorImage, Mesh, Painter, Pos2, Rect, Shape, TextureHandle, TextureOptions, epaint::Vertex, pos2,
    vec2,
};
use kokodoc_engine::limits::limits;
use kokodoc_engine::pages::{PageEntry, PageId, PageKey, Thing};
use kokodoc_engine::pdf::{Matrix, Point, Rect as Area};
use kokodoc_engine::render::{PageWeight, Renderer, Tile, TileId};

/// Uploading more per frame would make scrolling stutter.
const UPLOAD_PER_FRAME: usize = 24 << 20;
/// Pages up to this size are drawn in one piece.
const WHOLE_PIXELS: f32 = 6.0e6;
const WHOLE_SIDE: f32 = 4096.0;

struct Cached {
    texture: TextureHandle,
    bytes: usize,
    last_used: u64,
}

/// Where pages are shown: every place waits for its own pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Spot {
    Main,
    Panel,
}

/// Something that the user is moving: it is shown here even if the page was drawn with it elsewhere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lift {
    /// The page before the change.
    pub original: PageKey,
    pub thing: Thing,
    /// See [`kokodoc_engine::pages::Layers::place`].
    pub place: Matrix,
}

/// One of the pictures that a page consists of.
#[derive(Clone, Copy)]
struct Sheet {
    key: PageKey,
    /// Another page that looks the same outside of this area.
    like: Option<(PageKey, Area)>,
    /// For a lifted thing: the area outside of which there is nothing, and how far it has been moved since.
    alone: Option<(Area, Matrix)>,
}

/// The sheets of a page, the lowest first.
fn sheets(page: &PageEntry, lifts: &[Lift]) -> Vec<Sheet> {
    let Some(layers) = &page.layers else { return vec![Sheet { key: page.key, like: None, alone: None }] };
    let like = (layers.below != layers.original).then_some((layers.original, layers.hole));
    let lift = lifts.iter().find(|l| l.original == layers.original && l.thing == layers.thing);
    let moved = lift.and_then(|lift| Some(layers.place.invert()?.then(&lift.place)));
    let alone = Some((layers.area, moved.unwrap_or(Matrix::IDENTITY)));
    vec![Sheet { key: layers.below, like, alone: None }, Sheet { key: layers.above, like: None, alone }]
}

/// Whether a picture shows a part of `area` (in points).
fn covers(id: &TileId, area: &Area) -> bool {
    let scale = id.scale();
    let (x, y) = (id.x as f32 / scale, id.y as f32 / scale);
    let (width, height) = (id.width as f32 / scale, id.height as f32 / scale);
    x < area.x1 && x + width > area.x0 && y < area.y1 && y + height > area.y0
}

/// Squares that cover the visible part of something, whose size is given in whole pixels.
fn squares(key: PageKey, scale: f32, side: f32, whole: Rect, visible: Rect) -> Vec<TileId> {
    let area = visible.expand(side / 4.0).intersect(whole);
    if !area.is_positive() {
        return Vec::new();
    }
    let cells = |from: f32, to: f32| (from / side).floor() as i32..(to / side).ceil() as i32;
    let square = |row: i32, column: i32| {
        let min = pos2(column as f32 * side, row as f32 * side);
        let cell = Rect::from_min_size(min, vec2(side, side)).intersect(whole);
        let [width, height] = [cell.width(), cell.height()].map(|s| s.max(0.0) as u32);
        (width > 0 && height > 0).then(|| TileId::new(key, scale, cell.min.x as i32, cell.min.y as i32, width, height))
    };
    cells(area.top(), area.bottom())
        .flat_map(|row| cells(area.left(), area.right()).filter_map(move |column| square(row, column)))
        .collect()
}

#[derive(Default)]
pub struct TileCache {
    tiles: HashMap<TileId, Cached>,
    /// The last version of a page that was shown completely. While a page is being edited it stands in for
    /// the next version until that is drawn; otherwise the page would flicker with every letter.
    complete: HashMap<(PageId, Spot), PageEntry>,
    by_page: HashMap<PageKey, Vec<TileId>>,
    weights: HashMap<PageKey, PageWeight>,
    arrived: VecDeque<Tile>,
    bytes: usize,
    frame: u64,
    /// A neutral multiplier applied by the GPU. Textures always keep their original colours.
    pub(crate) paper: Color32,
}

impl TileCache {
    /// Takes finished pictures from the renderer. Call once per frame.
    pub fn begin_frame(&mut self, ctx: &egui::Context, renderer: &Renderer, brightness: u8) {
        self.paper = crate::theme::paper(ctx, brightness);
        self.frame += 1;
        self.arrived.extend(renderer.take_results());
        let mut uploaded = 0;
        while uploaded < UPLOAD_PER_FRAME
            && let Some(tile) = self.arrived.pop_front()
        {
            uploaded += tile.rgba.len();
            self.insert(ctx, tile);
        }
        if !self.arrived.is_empty() {
            ctx.request_repaint();
        }
        self.evict();
    }

    fn insert(&mut self, ctx: &egui::Context, tile: Tile) {
        self.weights.insert(tile.id.page, PageWeight::of(&tile.stats));
        let size = [tile.id.width as usize, tile.id.height as usize];
        let bytes = tile.rgba.len();
        let image = ColorImage::from_rgba_premultiplied(size, &tile.rgba);
        let texture = ctx.load_texture("page", image, TextureOptions::LINEAR);
        let cached = Cached { texture, bytes, last_used: self.frame };
        if let Some(old) = self.tiles.insert(tile.id, cached) {
            self.bytes -= old.bytes;
        } else {
            self.by_page.entry(tile.id.page).or_default().push(tile.id);
        }
        self.bytes += bytes;
    }

    /// Drops the pictures that were not used for the longest time.
    fn evict(&mut self) {
        let budget = limits().textures;
        if self.bytes <= budget {
            return;
        }
        let mut old: Vec<(u64, TileId)> =
            self.tiles.iter().filter(|(_, c)| c.last_used + 2 < self.frame).map(|(id, c)| (c.last_used, *id)).collect();
        old.sort_by_key(|(used, _)| *used);
        for (_, id) in old {
            if self.bytes <= budget * 3 / 4 {
                break;
            }
            self.remove(id);
        }
    }

    fn remove(&mut self, id: TileId) {
        if let Some(cached) = self.tiles.remove(&id) {
            self.bytes -= cached.bytes;
        }
        if let Some(list) = self.by_page.get_mut(&id.page) {
            list.retain(|t| *t != id);
            if list.is_empty() {
                self.by_page.remove(&id.page);
            }
        }
    }

    /// Whether there is anything to show for the page.
    pub fn has_page(&self, page: &PageEntry) -> bool {
        self.has_pictures(page) || self.stand_in(page, Spot::Main).is_some()
    }

    fn has_pictures(&self, page: &PageEntry) -> bool {
        sheets(page, &[]).iter().any(|sheet| self.by_page.contains_key(&sheet.key))
    }

    /// All pictures that the page needs at a place are there.
    pub fn is_complete(&mut self, page: &PageEntry, spot: Spot) {
        let old = self.complete.insert((page.id, spot), *page);
        // Nobody will see an earlier version of a lifted thing again.
        if let Some(above) = old.and_then(|old| old.layers).map(|layers| layers.above)
            && page.layers.is_none_or(|layers| layers.above != above)
        {
            let ids = self.by_page.get(&above).cloned().unwrap_or_default();
            ids.into_iter().for_each(|id| self.remove(id));
        }
    }

    /// A preview belongs only to the layered picture. Undo may reuse the same page key
    /// for the whole page, which already includes the original connectors.
    pub fn shows_lift(&self, page: PageId, lift: Lift) -> bool {
        self.complete
            .get(&(page, Spot::Main))
            .and_then(|e| e.layers)
            .is_some_and(|l| l.original == lift.original && l.thing == lift.thing)
    }

    /// The version of a page that is shown while the present one is not ready.
    fn stand_in(&self, page: &PageEntry, spot: Spot) -> Option<&PageEntry> {
        let old = self.complete.get(&(page.id, spot))?;
        let same_size = old.width == page.width && old.height == page.height;
        // Word and diagram previews keep the page key. Previous complete layers are
        // still needed until the replacement glyphs arrive on the graphics card.
        let changed = old.key != page.key
            || (old.layers.map(|l| l.above) != page.layers.map(|l| l.above)
                && [old, page]
                    .iter()
                    .any(|e| e.layers.is_some_and(|l| l.original == e.key && !matches!(l.thing, Thing::Diagram(_)))));
        (changed && same_size && self.has_pictures(old)).then_some(old)
    }

    /// All pictures that belong to a sheet, including those of another page that looks the same there.
    fn pictures(&self, sheet: &Sheet) -> Vec<TileId> {
        let mut ids = self.by_page.get(&sheet.key).cloned().unwrap_or_default();
        if let Some((key, hole)) = &sheet.like {
            let others = self.by_page.get(key).into_iter().flatten();
            ids.extend(others.filter(|id| !covers(id, hole)));
        }
        ids
    }

    /// How hard a page is to draw, as far as it is known.
    fn weight(&self, doc: u64, renderer: &Renderer, page: &PageEntry) -> PageWeight {
        let known = |page: &PageEntry| {
            let key = page.layers.map_or(page.key, |layers| layers.original);
            // The page may be interpreted already without having been drawn.
            let list = || renderer.cached_list(doc, key).map(|l| PageWeight::of(l.stats()));
            self.weights.get(&key).copied().or_else(list)
        };
        let earlier = self.complete.get(&(page.id, Spot::Main));
        known(page).or_else(|| earlier.and_then(known)).unwrap_or(PageWeight::Light)
    }

    /// Rectangles needed to show a page at `scale` pixels per point. `visible` limits them to a part of
    /// the page, in pixels. The bool tells whether the rectangle is missing.
    pub fn needed(
        &mut self,
        doc: u64,
        renderer: &Renderer,
        page: &PageEntry,
        scale: f32,
        visible: Rect,
        lifts: &[Lift],
    ) -> Vec<(TileId, bool)> {
        let size = vec2((page.width * scale).ceil().max(1.0), (page.height * scale).ceil().max(1.0));
        let weight = self.weight(doc, renderer, page);
        let mut result = Vec::new();
        // What is being changed comes first.
        for sheet in sheets(page, lifts).iter().rev() {
            let (mut ids, visible) = if let Some((area, moved)) = sheet.alone {
                let (min, max) = ((area.x0 * scale).floor(), (area.x1 * scale).ceil());
                let whole =
                    Rect::from_min_max(pos2(min, (area.y0 * scale).floor()), pos2(max, (area.y1 * scale).ceil()));
                // The part of the thing that will be visible after it has been moved.
                let [min, max] = [visible.min, visible.max].map(|p| Point::new(p.x / scale, p.y / scale));
                let back = moved.invert().unwrap_or(Matrix::IDENTITY);
                let seen = back.apply_rect(&Area::new(min.x, min.y, max.x, max.y));
                let corner = |x: f32, y: f32| pos2(x * scale, y * scale);
                let seen = Rect::from_min_max(corner(seen.x0, seen.y0), corner(seen.x1, seen.y1));
                (squares(sheet.key, scale, 1024.0, whole, seen), seen)
            } else {
                let (w, h) = (size.x, size.y);
                let fits = w * h <= WHOLE_PIXELS && w.max(h) <= WHOLE_SIDE;
                if fits && (weight != PageWeight::Vector || w * h < 250_000.0) {
                    (vec![TileId::new(sheet.key, scale, 0, 0, w as u32, h as u32)], visible)
                } else {
                    let side = if weight == PageWeight::Vector { 384.0 } else { 1024.0 };
                    let whole = Rect::from_min_size(Pos2::ZERO, size);
                    (squares(sheet.key, scale, side, whole, visible), visible)
                }
            };
            // The middle of the view first.
            let distance = |id: &TileId| {
                let middle = pos2(id.x as f32 + id.width as f32 / 2.0, id.y as f32 + id.height as f32 / 2.0);
                middle.distance_sq(visible.center())
            };
            ids.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
            for id in ids {
                let same = sheet.like.filter(|(_, hole)| !self.tiles.contains_key(&id) && !covers(&id, hole));
                let found = self.tiles.get_mut(&same.map_or(id, |(key, _)| id.on(key)));
                let missing = found.map(|cached| cached.last_used = self.frame).is_none();
                result.push((id, missing));
            }
        }
        result
    }

    /// Paints the page as well as it is known. `is_sharp`: all pictures of this scale are there; then only they
    /// are painted. Otherwise everything is, and pictures closest to the wanted scale end up on top.
    ///
    /// Every pixel is painted as few times as possible: without a graphics card that takes most of the time.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        painter: &Painter,
        page: &PageEntry,
        rect: Rect,
        scale: f32,
        spot: Spot,
        is_sharp: bool,
        lifts: &[Lift],
    ) {
        let difference = |id: &TileId| (id.scale() / scale).ln().abs();
        let coarse_first = |ids: &mut Vec<TileId>| ids.sort_by(|a, b| difference(b).total_cmp(&difference(a)));
        let covers_page = |id: &TileId| {
            let size = [page.width * id.scale(), page.height * id.scale()];
            id.x == 0 && id.y == 0 && id.width as f32 + 1.0 > size[0] && id.height as f32 + 1.0 > size[1]
        };
        let old = self.stand_in(page, spot).copied().filter(|_| !is_sharp);
        // Sheets belong together: a new version takes the place of the old one when all of it is there.
        let is_layered = page.layers.is_some() || old.is_some_and(|old| old.layers.is_some());
        let (shown, old) = match old {
            Some(old) if is_layered => (old, None),
            old => (*page, old),
        };
        for sheet in sheets(&shown, lifts) {
            let mut ids = self.pictures(&sheet);
            if is_sharp {
                ids.retain(|id| id.scale() == scale);
            }
            if let Some((_, moved)) = sheet.alone {
                // Transparent pictures of several scales would show through each other.
                let best = ids.iter().min_by(|a, b| difference(a).total_cmp(&difference(b))).map(TileId::scale);
                ids.retain(|id| Some(id.scale()) == best);
                ids.into_iter().for_each(|id| self.paint_tile(painter, id, page.width, rect, &moved));
                continue;
            }
            if !is_sharp {
                coarse_first(&mut ids);
                let below = match (&old, &sheet.like) {
                    (Some(old), _) => {
                        // Coarse pictures of the new version would hide sharp ones of the old.
                        ids.retain(|id| id.scale() > 0.9 * scale);
                        sheets(old, &[]).iter().flat_map(|sheet| self.pictures(sheet)).collect()
                    }
                    // Better the thing at its old place than nothing.
                    (None, Some((key, _))) => self.by_page.get(key).cloned().unwrap_or_default(),
                    (None, None) => Vec::new(),
                };
                let mut all = below;
                coarse_first(&mut all);
                all.extend(ids);
                ids = all;
            }
            // What is below a picture of the whole page cannot be seen.
            match ids.iter().rposition(covers_page) {
                Some(at) => drop(ids.drain(..at)),
                None if is_sharp => {}
                None => drop(painter.rect_filled(rect, 0.0, self.paper)),
            }
            ids.into_iter().for_each(|id| self.paint_tile(painter, id, page.width, rect, &Matrix::IDENTITY));
        }
    }

    /// Paints a picture on the page rectangle on screen. `moved` is in points.
    fn paint_tile(&mut self, painter: &Painter, id: TileId, page_width: f32, rect: Rect, moved: &Matrix) {
        let Some(cached) = self.tiles.get_mut(&id) else { return };
        // Screen units per point, and per pixel of the picture.
        let zoom = rect.width() / page_width;
        let unit = zoom / id.scale();
        let area = Rect::from_min_size(
            rect.min + vec2(id.x as f32, id.y as f32) * unit,
            vec2(id.width as f32, id.height as f32) * unit,
        );
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let is_shifted = Matrix { e: 0.0, f: 0.0, ..*moved } == Matrix::IDENTITY;
        if is_shifted {
            // Whole pixels, so that letters stay sharp.
            let pixels = painter.ctx().pixels_per_point();
            let whole = |v: f32| (v * zoom * pixels).round() / pixels;
            let area = area.translate(vec2(whole(moved.e), whole(moved.f)));
            if area.intersects(painter.clip_rect()) {
                cached.last_used = self.frame;
                painter.image(cached.texture.id(), area, uv, self.paper);
            }
            return;
        }
        cached.last_used = self.frame;
        let mut mesh = Mesh::with_texture(cached.texture.id());
        let corners = [(area.left_top(), uv.left_top()), (area.right_top(), uv.right_top())];
        let corners = corners.into_iter().chain([(area.left_bottom(), uv.left_bottom()), (area.max, uv.max)]);
        mesh.vertices.extend(corners.map(|(at, uv)| {
            let at = moved.apply(Point::new((at.x - rect.min.x) / zoom, (at.y - rect.min.y) / zoom));
            Vertex { pos: rect.min + vec2(at.x, at.y) * zoom, uv, color: self.paper }
        }));
        mesh.indices.extend([0, 1, 2, 2, 1, 3]);
        painter.add(Shape::mesh(mesh));
    }

    /// Removes pictures of other scales once the wanted ones are complete: they only cost memory.
    pub fn drop_outdated(&mut self, page: &PageEntry, scale: f32) {
        for sheet in sheets(page, &[]) {
            let Some(ids) = self.by_page.get(&sheet.key) else { continue };
            // Small pictures (thumbnails) serve as a quick preview later.
            let outdated: Vec<TileId> =
                ids.iter().filter(|id| id.scale() != scale && id.width * id.height > 120_000).copied().collect();
            for id in outdated {
                self.remove(id);
            }
        }
    }

    pub fn memory(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kokodoc_engine::{pages::Layers, pdf::PageInfo};

    #[test]
    fn undo_does_not_repeat_a_connector_preview_on_the_original_page() {
        let mut cache = TileCache::default();
        let original = PageEntry::new(&PageInfo::default());
        let lift = Lift { original: original.key, thing: Thing::Diagram(42), place: Matrix::translate(10., 4.) };
        let mut moving = original;
        moving.layers = Some(Layers {
            below: PageKey::new(),
            above: PageKey::new(),
            original: original.key,
            hole: Area::EMPTY,
            area: Area::EMPTY,
            thing: lift.thing,
            place: Matrix::IDENTITY,
        });
        cache.is_complete(&moving, Spot::Main);
        assert!(cache.shows_lift(original.id, lift));
        cache.is_complete(&original, Spot::Main);
        assert!(!cache.shows_lift(original.id, lift));
    }
}
