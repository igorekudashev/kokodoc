//! Pictures of pages on the graphics card.
//!
//! The cache decides which rectangles of a page have to be drawn, keeps finished ones as textures, and
//! paints the best that is available: until a sharp picture is ready, an older one is stretched.

use std::collections::HashMap;
use std::collections::VecDeque;

use eframe::egui::{self, Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions, pos2, vec2};
use koko_engine::limits::limits;
use koko_engine::pages::{PageEntry, PageId, PageKey};
use koko_engine::render::{PageWeight, Renderer, Tile, TileId};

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

/// Whether a picture shows a part of `area` (in points).
fn covers(id: &TileId, area: &koko_engine::pdf::Rect) -> bool {
    let scale = id.scale();
    let (x, y) = (id.x as f32 / scale, id.y as f32 / scale);
    let (width, height) = (id.width as f32 / scale, id.height as f32 / scale);
    x < area.x1 && x + width > area.x0 && y < area.y1 && y + height > area.y0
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
}

impl TileCache {
    /// Takes finished pictures from the renderer. Call once per frame.
    pub fn begin_frame(&mut self, ctx: &egui::Context, renderer: &Renderer) {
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
        self.by_page.contains_key(&page.key) || self.stand_in(page, Spot::Main).is_some()
    }

    /// All pictures that the page needs at a place are there.
    pub fn is_complete(&mut self, page: &PageEntry, spot: Spot) {
        self.complete.insert((page.id, spot), *page);
    }

    /// The version of a page that is shown while the present one is not ready.
    fn stand_in(&self, page: &PageEntry, spot: Spot) -> Option<&PageEntry> {
        let old = self.complete.get(&(page.id, spot))?;
        let same_size = old.width == page.width && old.height == page.height;
        (old.key != page.key && same_size && self.by_page.contains_key(&old.key)).then_some(old)
    }

    /// All pictures that belong to a page, including those of another one that looks the same there.
    fn pictures(&self, page: &PageEntry) -> Vec<TileId> {
        let mut ids = self.by_page.get(&page.key).cloned().unwrap_or_default();
        if let Some(like) = &page.like {
            let others = self.by_page.get(&like.key).into_iter().flatten();
            ids.extend(others.filter(|id| !covers(id, &like.area)));
        }
        ids
    }

    /// How hard a page is to draw, as far as it is known.
    fn weight(&self, doc: u64, renderer: &Renderer, page: &PageEntry) -> PageWeight {
        let known = |key: PageKey| {
            // The page may be interpreted already without having been drawn.
            let list = || renderer.cached_list(doc, key).map(|l| PageWeight::of(l.stats()));
            self.weights.get(&key).copied().or_else(list)
        };
        let earlier = self.complete.get(&(page.id, Spot::Main)).map(|old| old.key);
        known(page.key).or_else(|| earlier.and_then(known)).unwrap_or(PageWeight::Light)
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
    ) -> Vec<(TileId, bool)> {
        let (w, h) = ((page.width * scale).ceil().max(1.0), (page.height * scale).ceil().max(1.0));
        let weight = self.weight(doc, renderer, page);
        let mut result = Vec::new();
        let mut add = |id: TileId, tiles: &mut HashMap<TileId, Cached>, frame: u64| {
            let same = page.like.filter(|like| !tiles.contains_key(&id) && !covers(&id, &like.area));
            let found = same.map_or(id, |like| id.on(like.key));
            let missing = match tiles.get_mut(&found) {
                Some(cached) => {
                    cached.last_used = frame;
                    false
                }
                None => true,
            };
            result.push((id, missing));
        };
        let whole = w * h <= WHOLE_PIXELS && w.max(h) <= WHOLE_SIDE;
        if whole && (weight != PageWeight::Vector || w * h < 250_000.0) {
            add(TileId::new(page.key, scale, 0, 0, w as u32, h as u32), &mut self.tiles, self.frame);
            return result;
        }
        let side = if weight == PageWeight::Vector { 384.0 } else { 1024.0 };
        let area = visible.expand(side / 4.0).intersect(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h)));
        if !area.is_positive() {
            return result;
        }
        let cells = |from: f32, to: f32| (from / side).floor() as i32..(to / side).ceil() as i32;
        for row in cells(area.top(), area.bottom()) {
            for column in cells(area.left(), area.right()) {
                let (x, y) = (column as f32 * side, row as f32 * side);
                let (tw, th) = (side.min(w - x), side.min(h - y));
                if tw >= 1.0 && th >= 1.0 {
                    let id = TileId::new(page.key, scale, x as i32, y as i32, tw as u32, th as u32);
                    add(id, &mut self.tiles, self.frame);
                }
            }
        }
        // The middle of the view first.
        let center = visible.center();
        let distance = |id: &TileId| {
            let middle = pos2(id.x as f32 + id.width as f32 / 2.0, id.y as f32 + id.height as f32 / 2.0);
            middle.distance_sq(center)
        };
        result.sort_by(|(a, _), (b, _)| distance(a).total_cmp(&distance(b)));
        result
    }

    /// Paints the page as well as it is known. `is_sharp`: all pictures of this scale are there; then only they
    /// are painted. Otherwise everything is, and pictures closest to the wanted scale end up on top.
    ///
    /// Every pixel is painted as few times as possible: without a graphics card that takes most of the time.
    pub fn paint(&mut self, painter: &Painter, page: &PageEntry, rect: Rect, scale: f32, spot: Spot, is_sharp: bool) {
        let mut ids = self.pictures(page);
        let difference = |id: &TileId| (id.scale() / scale).ln().abs();
        let covers_page = |id: &TileId| {
            let size = [page.width * id.scale(), page.height * id.scale()];
            id.x == 0 && id.y == 0 && id.width as f32 + 1.0 > size[0] && id.height as f32 + 1.0 > size[1]
        };
        if is_sharp {
            ids.retain(|id| id.scale() == scale);
        } else if let Some(old) = self.stand_in(page, spot) {
            // Coarse pictures of the new version would hide sharp ones of the old.
            ids.retain(|id| id.page == page.key && id.scale() > 0.9 * scale);
            ids.extend(self.pictures(old));
            ids.sort_by(|a, b| {
                (a.page == page.key).cmp(&(b.page == page.key)).then(difference(b).total_cmp(&difference(a)))
            });
        } else {
            ids.sort_by(|a, b| difference(b).total_cmp(&difference(a)));
        }
        // What is below a picture of the whole page cannot be seen.
        match ids.iter().rposition(covers_page) {
            Some(at) => drop(ids.drain(..at)),
            None if is_sharp => {}
            None => drop(painter.rect_filled(rect, 0.0, Color32::WHITE)),
        }
        for id in ids {
            // Map pixels of the tile's own scale to the page rectangle on screen.
            let unit = rect.width() / (page.width * id.scale());
            let min = rect.min + vec2(id.x as f32, id.y as f32) * unit;
            let area = Rect::from_min_size(min, vec2(id.width as f32, id.height as f32) * unit);
            if !area.intersects(painter.clip_rect()) {
                continue;
            }
            let Some(cached) = self.tiles.get_mut(&id) else { continue };
            cached.last_used = self.frame;
            let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            painter.image(cached.texture.id(), area, uv, Color32::WHITE);
        }
    }

    /// Removes pictures of other scales once the wanted ones are complete: they only cost memory.
    pub fn drop_outdated(&mut self, page: PageKey, scale: f32) {
        let Some(ids) = self.by_page.get(&page) else { return };
        // Small pictures (thumbnails) serve as a quick preview later.
        let outdated: Vec<TileId> =
            ids.iter().filter(|id| id.scale() != scale && id.width * id.height > 120_000).copied().collect();
        for id in outdated {
            self.remove(id);
        }
    }

    pub fn memory(&self) -> usize {
        self.bytes
    }
}
