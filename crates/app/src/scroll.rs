//! Scrolling with double precision.
//!
//! egui stores scroll offsets as `f32`, which is too coarse for documents that are millions of pixels
//! high: pages would visibly tremble. This scroller keeps `f64` offsets and draws its own scroll bars.

use eframe::egui::{Align2, Color32, FontId, Id, Rect, Sense, Ui, pos2, vec2};

pub const BAR: f32 = 12.0;
const MIN_HANDLE: f32 = 32.0;

/// One direction of scrolling.
#[derive(Clone, Copy, Debug, Default)]
pub struct Axis {
    pub offset: f64,
    /// Where an animated scroll is heading.
    target: Option<f64>,
    /// Distance between the pointer and the top of the handle while it is dragged.
    grab: Option<f32>,
}

impl Axis {
    pub fn max(content: f64, view: f32) -> f64 {
        (content - f64::from(view)).max(0.0)
    }

    pub fn jump(&mut self, offset: f64) {
        self.offset = offset;
        self.target = None;
    }

    pub fn glide(&mut self, offset: f64) {
        self.target = Some(offset);
    }

    /// Final position of a running animation, otherwise the current one.
    pub fn destination(&self) -> f64 {
        self.target.unwrap_or(self.offset)
    }

    pub fn is_dragged(&self) -> bool {
        self.grab.is_some()
    }

    pub fn scroll_by(&mut self, delta: f64) {
        if delta != 0.0 {
            self.offset += delta;
            self.target = None;
        }
    }

    /// Moves the offset and the end of a running animation when the view itself has moved.
    pub fn shift(&mut self, delta: f64) {
        self.offset += delta;
        self.target = self.target.map(|t| t + delta);
    }

    /// Moves an animation forward and keeps the offset inside the content.
    pub fn advance(&mut self, ui: &Ui, content: f64, view: f32) {
        let max = Self::max(content, view);
        if let Some(target) = self.target {
            let target = target.clamp(0.0, max);
            let dt = f64::from(ui.input(|i| i.stable_dt).min(0.05));
            let step = 1.0 - (-dt * 18.0).exp();
            self.offset += (target - self.offset) * step;
            if (target - self.offset).abs() < 0.5 {
                self.offset = target;
                self.target = None;
            }
            ui.ctx().request_repaint();
        }
        self.offset = self.offset.clamp(0.0, max);
    }

    /// Draws a scroll bar along the right (vertical) or bottom (horizontal) edge of `area`. While the
    /// handle is dragged, `label` is shown next to it.
    pub fn bar(&mut self, ui: &mut Ui, id: Id, area: Rect, content: f64, vertical: bool, label: Option<String>) {
        let view = if vertical { area.height() } else { area.width() };
        if content <= f64::from(view) + 0.5 {
            self.grab = None;
            return;
        }
        let track = if vertical {
            Rect::from_min_max(pos2(area.right() - BAR, area.top()), area.max)
        } else {
            Rect::from_min_max(pos2(area.left(), area.bottom() - BAR), area.max)
        };
        let (start, length) = if vertical { (track.top(), track.height()) } else { (track.left(), track.width()) };
        let max = Self::max(content, view);
        let handle = (f64::from(view) / content * f64::from(length)).max(f64::from(MIN_HANDLE)) as f32;
        let free = (length - handle).max(1.0);
        let at = start + (self.offset / max) as f32 * free;

        let response = ui.interact(track, id, Sense::click_and_drag());
        if let Some(pointer) = response.interact_pointer_pos() {
            let p = if vertical { pointer.y } else { pointer.x };
            // Grabbing the handle keeps the pointer where it is; a click on the track centres the handle.
            let grab = *self.grab.get_or_insert(if (at..=at + handle).contains(&p) { p - at } else { handle / 2.0 });
            self.jump((f64::from((p - grab - start) / free) * max).clamp(0.0, max));
        } else {
            self.grab = None;
        }

        let active = response.hovered() || self.grab.is_some();
        let at = start + (self.offset / max) as f32 * free;
        let thickness = if active { 8.0 } else { 5.0 };
        let rect = if vertical {
            Rect::from_min_size(pos2(track.right() - thickness - 2.0, at), vec2(thickness, handle))
        } else {
            Rect::from_min_size(pos2(at, track.bottom() - thickness - 2.0), vec2(handle, thickness))
        };
        let strength = if self.grab.is_some() {
            150
        } else if active {
            120
        } else {
            80
        };
        let color = if ui.visuals().dark_mode {
            Color32::from_white_alpha(strength)
        } else {
            Color32::from_black_alpha(strength)
        };
        ui.painter().rect_filled(rect, thickness / 2.0, color);

        if let (Some(label), true) = (label, self.grab.is_some()) {
            let galley = ui.painter().layout_no_wrap(label, FontId::proportional(13.0), ui.visuals().text_color());
            let size = galley.size() + vec2(16.0, 10.0);
            let center = if vertical {
                pos2(track.left() - size.x / 2.0 - 8.0, rect.center().y)
            } else {
                pos2(rect.center().x, track.top() - size.y / 2.0 - 8.0)
            };
            let bubble = Rect::from_center_size(center, size);
            ui.painter().rect_filled(bubble, 5.0, ui.visuals().window_fill);
            ui.painter().galley(
                Align2::CENTER_CENTER.align_size_within_rect(galley.size(), bubble).min,
                galley,
                Color32::PLACEHOLDER,
            );
        }
    }
}
