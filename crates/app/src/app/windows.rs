//! Native windows share one egui context, texture cache, renderer and set of preferences.
//! Only the UI thread enters a viewport callback. Worker threads wake a viewport by id, never by
//! taking the desktop lock. A move transfers the slot, including any uncommitted typing session.

use std::num::NonZeroIsize;
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, Context, FontId, Frame, Key, Margin, PointerButton, Pos2, Rect, Sense, Stroke, Ui,
    ViewportBuilder, ViewportCommand as Cmd, ViewportId, pos2, vec2,
};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};

use super::{App, Desktop, MAX_FAILED_FRAMES, Slot, Window, crash, guarded, messages};
use crate::commands::UiCommand;
use crate::theme::{self, icon};

const ROOT: ViewportId = ViewportId::ROOT;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, GetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::WindowFromPoint;

struct Owner(NonZeroIsize);

impl HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let handle = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
        // The active window is owned by this UI thread. The dialog copies the handle synchronously.
        Ok(unsafe { WindowHandle::borrow_raw(handle) })
    }
}

impl HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _: &Context, input: &mut egui::RawInput) {
        // A final WM_MOUSELEAVE can make winit forget the pointer position just before
        // WM_LBUTTONUP. In that case egui would never see a release outside the window.
        let desk = self.desktop.lock();
        let Some(drag) = &desk.drag else { return };
        if drag.from != input.viewport_id
            || !drag.captured
            || !unsafe { GetCapture() }.is_null()
            || input
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }))
        {
            return;
        }
        let Some(w) = desk.windows().find(|w| w.id == drag.from) else { return };
        let pos = crate::files::cursor_position()
            .map_or(Pos2::ZERO, |screen| ((screen - w.strip.origin) / w.strip.scale).to_pos2());
        input.events.push(egui::Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if let Some(incoming) = &self.incoming {
            for files in incoming.try_iter() {
                self.desktop.lock().launch(files);
                if ctx.input(|i| i.viewport().visible() == Some(false)) {
                    ctx.send_viewport_cmd(Cmd::RequestPaintWhileHidden);
                }
            }
        }
        // The framework also closes an occluded root after a logic-only pass. Protect its
        // unsaved documents and all other windows before a UI pass is even scheduled.
        if ctx.input(|i| i.viewport().close_requested()) {
            let mut desk = self.desktop.lock();
            if !desk.others.is_empty() || desk.window.unsettled().is_some() || desk.window.dialogs.pending() {
                ctx.send_viewport_cmd(Cmd::CancelClose);
                if !desk.window.tabs.is_empty() {
                    desk.window.quitting = true;
                    if ctx.input(|i| i.viewport().visible() == Some(false)) {
                        ctx.send_viewport_cmd(Cmd::Minimized(false));
                        ctx.send_viewport_cmd(Cmd::Focus);
                    }
                }
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.desktop.lock().window.dialogs.set_owner(frame);
        self.ui(ui);
    }

    fn on_exit(&mut self) {
        let desk = self.desktop.lock();
        desk.settings.save();
        desk.renderer.shutdown();
    }
}

impl App {
    pub fn ui(&mut self, ui: &mut Ui) {
        let mut desk = self.desktop.lock();
        desk.draw_window(ui);
        if desk.others.is_empty() {
            return;
        }
        let children: Vec<_> = desk.others.iter().map(|w| (w.id, w.builder.clone())).collect();
        drop(desk);
        for (id, builder) in children {
            let desktop = std::sync::Arc::downgrade(&self.desktop);
            ui.ctx().show_viewport_deferred(id, builder, move |ui, _| {
                let Some(desktop) = desktop.upgrade() else { return };
                let mut desk = desktop.lock();
                let Desktop { window, others, .. } = &mut *desk;
                let Some(child) = others.iter_mut().find(|w| w.id == id) else { return };
                std::mem::swap(window, child);
                desk.draw_window(ui);
                let Desktop { window, others, .. } = &mut *desk;
                let slot = others.iter_mut().find(|w| w.id == ROOT).unwrap();
                std::mem::swap(window, slot);
                if slot.tabs.is_empty() {
                    others.retain(|w| w.id != id);
                    ui.ctx().request_repaint_of(ROOT);
                    if window.tabs.is_empty() && others.is_empty() {
                        ui.ctx().send_viewport_cmd_to(ROOT, Cmd::Close);
                    }
                }
            });
        }
    }
}

impl Window {
    fn unsettled(&self) -> Option<usize> {
        self.find(|t| {
            let status = t.session.status();
            status.phase == kokodoc_engine::session::Phase::Ready
                && (status.modified || t.has_typed() || status.busy.is_some())
        })
    }

    fn title(&self) -> String {
        self.document().map_or_else(|| "Новая вкладка".into(), |tab| tab.title(&tab.session.status()))
    }

    fn show(&self, ctx: &Context) {
        ctx.send_viewport_cmd_to(self.id, Cmd::Minimized(false));
        ctx.send_viewport_cmd_to(self.id, Cmd::Focus);
    }
}

impl Desktop {
    fn draw_window(&mut self, ui: &mut Ui) {
        if self.window.tabs.is_empty() {
            return; // the root is hidden while other windows remain
        }
        let ctx = ui.ctx();
        let id = self.window.id;
        let (size, maximized, focused) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map(|r| r.size()), v.maximized.unwrap_or(false), v.focused.unwrap_or(false))
        });
        if focused
            && self.window.strip.hwnd == 0
            && let Some(hwnd) = NonZeroIsize::new(unsafe { GetActiveWindow() } as isize)
        {
            self.window.strip.hwnd = hwnd.get();
            if id != ROOT {
                self.window.dialogs.set_owner(&Owner(hwnd));
            }
        }
        if focused || (id == ROOT && self.others.is_empty()) {
            self.settings.maximized = maximized;
            if let Some(size) = size.filter(|_| !maximized) {
                self.settings.window = Some((size.x, size.y));
            }
        }
        let mode = match self.settings.dark {
            Some(true) => egui::SystemTheme::Dark,
            Some(false) => egui::SystemTheme::Light,
            None => egui::SystemTheme::SystemDefault,
        };
        if self.window.theme != Some(mode) {
            self.window.theme = Some(mode);
            ctx.send_viewport_cmd(Cmd::SetTheme(mode));
        }
        let drawn = guarded(|| {
            self.draw(ui);
            Ok(())
        });
        match drawn {
            Ok(()) => self.window.failed_frames = 0,
            Err(e) if self.window.failed_frames < MAX_FAILED_FRAMES => {
                self.window.failed_frames += 1;
                self.toast(ui.ctx(), messages::explain(&e.message), true);
                ui.ctx().request_repaint();
            }
            Err(_) => crash::give_up(),
        }
        if self.window.tabs.is_empty() {
            self.renderer.clear_window(id.0.value());
            self.drag = None;
            if id == ROOT {
                if let Some(other) = self.others.first() {
                    // eframe exits when the root closes. Let it host the remaining independent
                    // viewports invisibly instead. The last child closes it on its way out.
                    ui.ctx().send_viewport_cmd(Cmd::CancelClose);
                    ui.ctx().send_viewport_cmd(Cmd::Visible(false));
                    if self.window.quitting {
                        other.show(ui.ctx());
                    }
                } else {
                    ui.ctx().send_viewport_cmd(Cmd::Close);
                }
            }
        }
    }

    pub(super) fn quit(&mut self, ctx: &Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.window.quitting = true;
            if self.window.id == ROOT
                && (!self.others.is_empty() || self.window.unsettled().is_some() || self.window.dialogs.pending())
            {
                ctx.send_viewport_cmd(Cmd::CancelClose);
            }
        }
        if !self.window.quitting || self.window.question.is_some() || self.window.dialogs.pending() {
            return;
        }
        match self.window.unsettled() {
            Some(i) if !self.window.tabs[i].document.as_ref().unwrap().close_when_saved => self.close_tab(i),
            Some(_) => {}
            None => self.window.tabs.clear(),
        }
    }

    pub(super) fn detach(&mut self, index: Option<usize>, at: Option<Pos2>) {
        if self.window.blocked() || (index.is_some() && self.window.tabs.len() < 2) {
            return;
        }
        let mut child = self.new_window(at);
        if let Some(index) = index {
            child.tabs.clear();
            child.insert(0, self.window.take(index));
        }
        self.others.push(child);
        self.ctx.request_repaint_of(ROOT);
        self.ctx.request_repaint_of(self.window.id);
    }

    /// A second launch has its own window, unless all its documents are already open.
    fn launch(&mut self, files: Vec<std::path::PathBuf>) {
        let child = self.new_window(None);
        let root = std::mem::replace(&mut self.window, child);
        self.others.push(root);
        for file in &files {
            self.open(file);
        }
        let root = self.others.pop().unwrap();
        let child = std::mem::replace(&mut self.window, root);
        if files.is_empty() || child.document().is_some() {
            self.others.push(child);
        }
        self.ctx.request_repaint_of(ROOT);
    }

    fn new_window(&mut self, at: Option<Pos2>) -> Window {
        let id = ViewportId::from_hash_of(("kokodoc", self.next_window));
        self.next_window += 1;
        let size = self.settings.window.unwrap_or((1120., 780.));
        let mut builder = ViewportBuilder::default()
            .with_title("kokodoc")
            .with_inner_size([size.0, size.1])
            .with_min_inner_size([560., 400.])
            .with_active(true);
        if let Some(at) = at {
            builder = builder.with_position(at);
        }
        Window::new(&self.ctx, id, builder)
    }

    fn transfer(&mut self, index: usize, target: Target) {
        if self.window.blocked() || index >= self.window.tabs.len() {
            return;
        }
        if target.id == self.window.id {
            let index_after_removal = target.gap.saturating_sub(usize::from(index < target.gap));
            let slot = self.window.take(index);
            self.window.insert(index_after_removal.min(self.window.tabs.len()), slot);
        } else if let Some(other) =
            self.others.iter_mut().find(|w| w.id == target.id && !w.blocked() && !w.tabs.is_empty())
        {
            let slot = self.window.take(index);
            other.insert(target.gap.min(other.tabs.len()), slot);
            other.show(&self.ctx);
        }
        self.ctx.request_repaint_of(self.window.id);
    }
}

#[derive(Default)]
pub(super) struct Strip {
    hwnd: isize,
    /// Window geometry in physical desktop pixels, tabs in local egui points.
    origin: Pos2,
    scale: f32,
    width: f32,
    tabs: Vec<(usize, Rect)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Target {
    id: ViewportId,
    gap: usize,
}

pub(super) struct Drag {
    from: ViewportId,
    captured: bool,
    tab: std::sync::Arc<kokodoc_engine::safety::Mutex<ViewportId>>,
    target: Option<Target>,
}

enum Action {
    Open,
    Select(usize),
    Close(usize),
    Grab(usize),
    Detach(usize),
    Move(usize, Target),
}

impl Strip {
    fn layout(&mut self, ui: &Ui) {
        self.scale = ui.ctx().pixels_per_point();
        self.origin = ui.input(|i| i.viewport().inner_rect.map_or(Pos2::ZERO, |r| r.min)) * self.scale;
        self.width = ui.available_width();
        self.tabs.clear();
    }

    fn gap_at(&self, screen: Pos2) -> Option<usize> {
        if self.tabs.is_empty() || self.scale <= 0. {
            return None;
        }
        let local = (screen - self.origin) / self.scale;
        if !(0.0..=self.width).contains(&local.x) || !(-30.0..=47.0).contains(&local.y) {
            return None;
        }
        Some(
            self.tabs
                .iter()
                .find(|(_, r)| local.x < r.center().x)
                .map_or_else(|| self.tabs.last().unwrap().0 + 1, |(i, _)| *i),
        )
    }

    fn marker(&self, ui: &Ui, gap: usize) {
        if let Some((_, last)) = self.tabs.last() {
            let x = self.tabs.iter().find(|(i, _)| *i >= gap).map_or(last.right() + 1., |(_, r)| r.left() - 1.);
            let accent = ui.visuals().hyperlink_color;
            ui.painter().vline(x, last.y_range(), Stroke::new(2., accent));
            ui.painter().circle_filled(pos2(x, last.top() + 2.), 3., accent);
        }
    }
}

impl Desktop {
    pub(super) fn tab_bar(&mut self, ui: &mut Ui) {
        let fill = theme::strip(ui);
        self.window.strip.layout(ui);
        let mut action = None;
        egui::Panel::top("tabs")
            .frame(Frame::new().fill(fill).inner_margin(Margin { left: 6, right: 6, top: 5, bottom: 0 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let width = ui.available_width();
                    let n = self.window.tabs.len();
                    let room = (width - 100.).max(100.);
                    let overflow = n as f32 * 94. > room;
                    let count = if overflow { (((room - 32.) / 94.) as usize).max(1) } else { n };
                    let start = (self.window.active / count * count).min(n - count);
                    let max = ((room - if overflow { 32. } else { 0. }) / count as f32 - 2.).clamp(72., 266.);
                    for i in start..start + count {
                        let tab = &self.window.tabs[i];
                        let (rect, response, close) = tab_button(ui, tab, i == self.window.active, max);
                        self.window.strip.tabs.push((i, rect));
                        if close || response.middle_clicked() {
                            action = Some(Action::Close(i));
                        } else if response.drag_started_by(PointerButton::Primary) {
                            action = Some(Action::Grab(i));
                        } else if response.clicked() {
                            action = Some(Action::Select(i));
                        }
                        response.context_menu(|ui| {
                            if ui.button("Новая вкладка").clicked() {
                                action = Some(Action::Open);
                            }
                            if n > 1 && ui.button("Перенести в новое окно").clicked() {
                                action = Some(Action::Detach(i));
                            }
                            for w in self.others.iter().filter(|w| !w.tabs.is_empty()) {
                                let label = format!("Перенести в окно «{}»", w.title());
                                if ui.add_enabled(!w.blocked(), egui::Button::new(label).truncate()).clicked() {
                                    action = Some(Action::Move(i, Target { id: w.id, gap: w.tabs.len() }));
                                }
                            }
                            ui.separator();
                            if ui.button("Закрыть вкладку").clicked() {
                                action = Some(Action::Close(i));
                            }
                        });
                    }
                    if overflow {
                        let button =
                            egui::Button::new(egui::RichText::new(icon::DOWN).font(theme::icon_font(12.))).frame(false);
                        egui::containers::menu::MenuButton::from_button(button)
                            .ui(ui, |ui| {
                                egui::ScrollArea::vertical().max_height(340.).show(ui, |ui| {
                                    for (i, slot) in self.window.tabs.iter().enumerate() {
                                        if ui.selectable_label(i == self.window.active, slot.title()).clicked() {
                                            action = Some(Action::Select(i));
                                        }
                                    }
                                });
                            })
                            .0
                            .on_hover_text("Все вкладки");
                    }
                    if theme::icon_button_sized(ui, icon::ADD, "Новая вкладка (Ctrl+T)", true, false, 28.0).clicked()
                    {
                        action = Some(Action::Open);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::controls(ui, &mut self.settings) {
                            for w in self.windows() {
                                ui.ctx().request_repaint_of(w.id);
                            }
                        }
                    });
                    if let Some(t) = self.drag.as_ref().and_then(|d| d.target).filter(|t| t.id == self.window.id) {
                        self.window.strip.marker(ui, t.gap);
                    }
                });
            });
        if let Some(action) = action
            && !self.window.blocked()
            && self.drag.is_none()
        {
            match action {
                Action::Open => self.perform(ui.ctx(), UiCommand::NewTab),
                Action::Close(i) => self.close_tab(i),
                Action::Select(i) => self.window.active = i,
                Action::Grab(i) => {
                    self.window.active = i;
                    self.drag = Some(Drag {
                        from: self.window.id,
                        tab: self.window.tabs[i].repaint.clone(),
                        target: None,
                        captured: !unsafe { GetCapture() }.is_null(),
                    });
                }
                Action::Detach(i) => self.detach(Some(i), None),
                Action::Move(i, target) => self.transfer(i, target),
            }
            ui.ctx().request_repaint();
        }
        self.follow_drag(ui.ctx());
    }

    fn target(&self, screen: Pos2) -> Option<Target> {
        let top = unsafe { WindowFromPoint(POINT { x: screen.x.round() as i32, y: screen.y.round() as i32 }) } as isize;
        self.windows().find_map(|w| {
            if w.blocked() || w.tabs.is_empty() || (w.strip.hwnd != 0 && w.strip.hwnd != top) {
                return None;
            }
            Some(Target { id: w.id, gap: w.strip.gap_at(screen)? })
        })
    }

    fn follow_drag(&mut self, ctx: &Context) {
        if !self.drag.as_ref().is_some_and(|d| d.from == self.window.id) {
            return;
        }
        let mut drag = self.drag.take().unwrap();
        let (down, released, cancel, at) = ctx.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.key_pressed(Key::Escape),
                i.pointer.interact_pos(),
            )
        });
        let at = at.or_else(|| crate::files::drag_position(ctx));
        let index = self.window.tabs.iter().position(|tab| std::sync::Arc::ptr_eq(&tab.repaint, &drag.tab));
        let active = (down || released)
            && !cancel
            && index.is_some()
            && !self.window.blocked()
            && (!drag.captured || ctx.input(|i| i.focused));
        let strip = &self.window.strip;
        let screen = at.map(|p| strip.origin + p.to_vec2() * strip.scale);
        let target = screen.filter(|_| active).and_then(|p| self.target(p));
        if drag.target != target || released {
            for t in [drag.target, target].into_iter().flatten() {
                ctx.request_repaint_of(t.id);
            }
            drag.target = target;
        }
        if !active {
            return;
        }
        let index = index.unwrap();
        if released {
            if let Some(t) = target {
                self.transfer(index, t);
            } else if let Some(p) = screen {
                let position = drop_position(p, strip.scale);
                if self.window.tabs.len() == 1 {
                    ctx.send_viewport_cmd(Cmd::Maximized(false));
                    ctx.send_viewport_cmd(Cmd::OuterPosition(position));
                } else {
                    self.detach(Some(index), Some(position));
                }
            }
            ctx.request_repaint();
            return;
        }
        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        ctx.request_repaint_after(Duration::from_millis(32));
        if let Some(p) = at
            && ctx.content_rect().contains(p)
            && target.is_none()
        {
            let hint = if self.window.tabs.len() > 1 {
                "Отпустите, чтобы открыть в новом окне"
            } else {
                "Переместить окно"
            };
            egui::Area::new(egui::Id::unique("drag-tab"))
                .fixed_pos(p + vec2(10., 14.))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .show(ctx, |ui| {
                    Frame::popup(ui.style()).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                        ui.label(hint);
                    });
                });
        }
        self.drag = Some(drag);
    }
}

/// Leave the title bar and enough of the tab strip within reach, including on monitors
/// with a negative desktop origin.
fn drop_position(p: Pos2, scale: f32) -> Pos2 {
    let mut at = p / scale - vec2(56., 48.);
    let point = POINT { x: p.x.round() as i32, y: p.y.round() as i32 };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
        let r = info.rcWork;
        at.x = at.x.min(r.right as f32 / scale - 320.).max(r.left as f32 / scale);
        at.y = at.y.min(r.bottom as f32 / scale - 150.).max(r.top as f32 / scale);
    }
    at
}

impl Slot {
    fn title(&self) -> String {
        self.document.as_ref().map_or_else(|| "Новая вкладка".into(), |t| t.title(&t.session.status()))
    }
}

fn tab_button(ui: &mut Ui, tab: &Slot, active: bool, max: f32) -> (Rect, egui::Response, bool) {
    let title = tab.title();
    let color = if active { ui.visuals().text_color() } else { theme::weak(ui) };
    let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), FontId::proportional(13.0), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max - 46.);
    let galley = ui.painter().layout_job(job);
    let width = (galley.size().x + 46.).min(max);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click_and_drag());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Tab, true, &title));
    let background = if active {
        ui.visuals().panel_fill
    } else if response.hovered() {
        ui.visuals().widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let corners = egui::CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 };
    ui.painter().rect_filled(rect, corners, background);
    let text_at = pos2(rect.left() + 12.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_at, galley, color);
    let cross = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(20.0, 20.0));
    let close = ui.interact(cross, response.id.with("close"), Sense::click()).on_hover_text("Закрыть (Ctrl+W)");
    if close.hovered() {
        ui.painter().rect_filled(cross, 4.0, ui.visuals().widgets.active.weak_bg_fill);
    }
    ui.painter().text(cross.center(), Align2::CENTER_CENTER, icon::CLOSE, theme::icon_font(9.0), theme::weak(ui));
    if response.hovered()
        && let Some(path) = tab.document.as_ref().and_then(|t| t.session.status().path)
    {
        response.clone().on_hover_text(path.display().to_string());
    }
    (rect, response, close.clicked())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        questions::{Answer, Question},
        settings::Settings,
    };
    use kokodoc_engine::session::Session;
    use std::{path::Path, sync::mpsc};

    fn wait(session: &Session) {
        let (send, received) = mpsc::channel();
        session.when_done(move || send.send(()).unwrap());
        received.recv_timeout(Duration::from_secs(8)).unwrap();
    }

    #[test]
    fn new_tab_does_not_consume_a_file_dialog_and_reuses_the_start_slot() {
        let ctx = Context::default();
        let mut app = App::new(&ctx, vec![], Settings::in_memory());
        app.prepare_answer(vec![Path::new("one.pdf").to_owned()]);
        {
            let mut desk = app.desktop.lock();
            desk.perform(&ctx, UiCommand::NewTab);
            assert_eq!(desk.window.tabs.len(), 2);
            assert!(!desk.window.dialogs.pending());
            assert!(desk.window.document().is_none());
            desk.perform(&ctx, UiCommand::Open);
            desk.use_picked(&ctx);
            assert_eq!(desk.window.tabs.len(), 2);
            assert_eq!(desk.window.title(), "one.pdf");
            desk.window.active = 0;
            desk.open(Path::new("one.pdf"));
            assert_eq!(desk.window.tabs.len(), 1);
            assert_eq!(desk.window.active, 0);
            desk.launch(vec!["one.pdf".into()]);
            assert!(desk.others.is_empty());
            desk.launch(Vec::new());
            assert_eq!(desk.others.len(), 1);
            assert!(desk.others[0].document().is_none());
        }
        eframe::App::on_exit(&mut app);
    }

    #[test]
    fn closing_last_document_returns_to_start_and_closing_start_exits() {
        let ctx = Context::default();
        let mut app = App::new(&ctx, vec![], Settings::in_memory());
        {
            let mut desk = app.desktop.lock();
            desk.open(Path::new("one.pdf"));
            desk.perform(&ctx, UiCommand::CloseTab);
            assert_eq!(desk.window.tabs.len(), 1);
            assert!(desk.window.document().is_none());
            desk.perform(&ctx, UiCommand::CloseTab);
            assert!(desk.window.tabs.is_empty());
        }
        eframe::App::on_exit(&mut app);
    }

    #[test]
    fn moving_unsaved_tab_preserves_zoom_search_and_undo_and_close_prompt() {
        let ctx = Context::default();
        let mut app = App::new(&ctx, vec![], Settings::in_memory());
        {
            let mut desk = app.desktop.lock();
            desk.join(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/kokodoc.png")]);
            let tab = desk.window.document_mut().unwrap();
            wait(&tab.session);
            let id = tab.session.id();
            tab.session.insert_blank(None);
            wait(&tab.session);
            assert_eq!(tab.session.status().pages.len(), 2);
            tab.view.set_percent(175.);
            tab.finder.text = "тест".to_owned();
            desk.perform(&ctx, UiCommand::NewTab);
            desk.detach(Some(0), None);
            assert!(desk.window.document().is_none());
            assert_eq!(desk.others.len(), 1);
            let Desktop { window, others, .. } = &mut *desk;
            std::mem::swap(window, &mut others[0]);
            assert_eq!(*window.tabs[0].repaint.lock(), window.id);
            window.quitting = true;
            desk.quit(&ctx);
            assert!(matches!(desk.window.question, Some(Question::Close { tab, .. }) if tab == id));
            desk.use_answer(&ctx, Answer::Cancel);
            desk.transfer(0, Target { id: ROOT, gap: 1 });
            assert!(desk.window.tabs.is_empty());
            let root = &desk.others[0];
            assert_eq!(*root.tabs[1].repaint.lock(), ROOT);
            let tab = root.document().unwrap();
            assert_eq!(tab.session.id(), id);
            assert!((tab.view.percent() - 175.).abs() < 0.01);
            assert_eq!(tab.finder.text, "тест");
            tab.session.undo();
            wait(&tab.session);
            assert_eq!(tab.session.status().pages.len(), 1);
        }
        eframe::App::on_exit(&mut app);
    }

    #[test]
    fn drop_gaps_use_target_dpi_and_monitor_origin() {
        let strip = Strip {
            hwnd: 0,
            origin: pos2(-1500., 120.),
            scale: 1.5,
            width: 900.,
            tabs: vec![
                (3, Rect::from_min_size(pos2(6., 5.), vec2(100., 30.))),
                (4, Rect::from_min_size(pos2(108., 5.), vec2(100., 30.))),
            ],
        };
        assert_eq!(strip.gap_at(pos2(-1480., 151.)), Some(3));
        assert_eq!(strip.gap_at(pos2(-1350., 151.)), Some(4));
        assert_eq!(strip.gap_at(pos2(-300., 151.)), Some(5));
        assert_eq!(strip.gap_at(pos2(-1350., 250.)), None);
        assert_eq!(strip.gap_at(pos2(5., 151.)), None);
    }
}
