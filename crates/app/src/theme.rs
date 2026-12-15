//! Fonts, colours and the small custom widgets that give the program its look.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Response, RichText, Sense,
    Stroke, Ui, Vec2, vec2,
};

/// Characters of "Segoe MDL2 Assets", the icon font that comes with Windows 10 and 11.
pub mod icon {
    pub const OPEN: &str = "\u{E8E5}";
    pub const SAVE: &str = "\u{E74E}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const SEARCH: &str = "\u{E721}";
    pub const ADD: &str = "\u{E710}";
    pub const CLOSE: &str = "\u{E711}";
    pub const ZOOM_IN: &str = "\u{E8A3}";
    pub const ZOOM_OUT: &str = "\u{E71F}";
    pub const FIT_WIDTH: &str = "\u{E9A6}";
    pub const PAGES: &str = "\u{E8A9}";
    pub const CONTENTS: &str = "\u{E8FD}";
    pub const UP: &str = "\u{E70E}";
    pub const DOWN: &str = "\u{E70D}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const PREVIOUS: &str = "\u{E76B}";
    pub const MORE: &str = "\u{E712}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const DOCUMENT: &str = "\u{E8A5}";
    pub const LOCK: &str = "\u{E72E}";
    pub const SELECT: &str = "\u{E8B0}";
}

const ICONS: &str = "icons";
const SEMIBOLD: &str = "semibold";

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Uses the fonts of Windows; egui's built-in fonts remain as a fallback.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let dir = std::path::Path::new(&root).join("Fonts");
    let mut load = |name: &str, files: &[&str]| -> bool {
        files.iter().find_map(|f| std::fs::read(dir.join(f)).ok()).is_some_and(|data| {
            fonts.font_data.insert(name.to_owned(), Arc::new(FontData::from_owned(data)));
            true
        })
    };
    let text = load("ui", &["segoeui.ttf", "tahoma.ttf", "arial.ttf"]);
    let bold = load("ui-semibold", &["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);
    let icons = load("ui-icons", &["SegoeIcons.ttf", "segmdl2.ttf"]);
    let symbols = load("ui-symbols", &["seguisym.ttf"]);

    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let family = |first: &[(&str, bool)]| -> Vec<String> {
        first.iter().filter(|(_, ok)| *ok).map(|(n, _)| (*n).to_owned()).chain(fallback.iter().cloned()).collect()
    };
    let proportional = family(&[("ui", text), ("ui-symbols", symbols)]);
    let semibold = family(&[("ui-semibold", bold), ("ui", text)]);
    let icons = family(&[("ui-icons", icons), ("ui-symbols", symbols)]);
    fonts.families.insert(FontFamily::Proportional, proportional);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semibold);
    fonts.families.insert(FontFamily::Name(ICONS.into()), icons);
    ctx.set_fonts(fonts);

    ctx.set_visuals_of(egui::Theme::Light, visuals(false));
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true));
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = vec2(6.0, 6.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        style.spacing.menu_margin = egui::Margin::same(6);
        style.interaction.selectable_labels = false;
        for (text_style, size) in [
            (egui::TextStyle::Body, 13.5),
            (egui::TextStyle::Button, 13.5),
            (egui::TextStyle::Small, 11.5),
            (egui::TextStyle::Heading, 20.0),
        ] {
            if let Some(font) = style.text_styles.get_mut(&text_style) {
                font.size = size;
            }
        }
    });
}

pub const ACCENT: Color32 = Color32::from_rgb(0x2F, 0x6F, 0xDE);

fn visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let gray = Color32::from_gray;
    let (panel, window, line, text, hover, press) = if dark {
        (gray(32), gray(40), gray(58), gray(228), gray(54), gray(66))
    } else {
        (gray(248), gray(255), gray(218), gray(32), gray(232), gray(220))
    };
    let radius = CornerRadius::same(5);
    v.panel_fill = panel;
    v.window_fill = window;
    v.window_stroke = Stroke::new(1.0, line);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = if dark { gray(24) } else { gray(255) };
    v.faint_bg_color = hover;
    v.hyperlink_color = if dark { Color32::from_rgb(0x7F, 0xAE, 0xFF) } else { ACCENT };
    v.selection.bg_fill = if dark { Color32::from_rgb(0x2A, 0x55, 0xA5) } else { Color32::from_rgb(0xBF, 0xD6, 0xFB) };
    v.selection.stroke = Stroke::new(1.0, if dark { gray(255) } else { gray(16) });
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = radius;
        w.expansion = 0.0;
        w.fg_stroke = Stroke::new(1.0, text);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, line);
    v.widgets.inactive.weak_bg_fill = if dark { gray(50) } else { gray(236) };
    v.widgets.inactive.bg_fill = v.widgets.inactive.weak_bg_fill;
    v.widgets.hovered.weak_bg_fill = hover;
    v.widgets.hovered.bg_fill = hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, line);
    v.widgets.active.weak_bg_fill = press;
    v.widgets.active.bg_fill = press;
    v.widgets.open.weak_bg_fill = hover;
    v
}

/// Background behind the pages.
pub fn desk(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_gray(22) } else { Color32::from_gray(226) }
}

pub fn weak(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_gray(150) } else { Color32::from_gray(105) }
}

/// Square button with an icon. The hint doubles as the accessible name.
pub fn icon_button(ui: &mut Ui, icon: &str, hint: &str, enabled: bool, selected: bool) -> Response {
    icon_button_sized(ui, icon, hint, enabled, selected, 32.0)
}

pub fn icon_button_sized(ui: &mut Ui, icon: &str, hint: &str, enabled: bool, selected: bool, size: f32) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, hint));
    if ui.is_rect_visible(rect) {
        let v = ui.visuals();
        let fill = if selected {
            v.selection.bg_fill
        } else if enabled && response.is_pointer_button_down_on() {
            v.widgets.active.weak_bg_fill
        } else if enabled && response.hovered() {
            v.widgets.hovered.weak_bg_fill
        } else {
            Color32::TRANSPARENT
        };
        let color = if !enabled {
            v.text_color().gamma_multiply(0.35)
        } else if selected {
            v.selection.stroke.color
        } else {
            v.text_color()
        };
        ui.painter().rect_filled(rect, 5.0, fill);
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, icon_font(size * 0.5), color);
    }
    response.on_hover_text(hint)
}

/// Icon followed by text, for buttons and menus.
pub fn icon_text(ui: &Ui, icon: &str, text: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let color = ui.visuals().text_color();
    let body = egui::TextStyle::Button.resolve(ui.style());
    let format =
        |font_id: FontId| egui::TextFormat { font_id, color, valign: egui::Align::Center, ..Default::default() };
    job.append(icon, 0.0, format(icon_font(body.size + 1.0)));
    job.append(text, 8.0, format(body));
    job
}

pub fn heading(text: impl Into<String>) -> RichText {
    RichText::new(text).font(semibold(20.0))
}

/// Thin vertical line between groups of toolbar buttons.
pub fn divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 24.0), Sense::hover());
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter().vline(rect.center().x, rect.y_range(), stroke);
}
