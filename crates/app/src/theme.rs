//! Fonts, colours and the small custom widgets that give the program its look.

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Response, RichText, Sense,
    Stroke, Ui, Vec2, vec2,
};

/// Characters of "Segoe MDL2 Assets", the icon font that comes with Windows 10 and 11.
pub mod icon {
    pub const OPEN: &str = "\u{E8E5}";
    pub const PRINT: &str = "\u{E749}";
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
    pub const SELECT: &str = "\u{E762}";
    pub const DELETE: &str = "\u{E74D}";
    pub const SAVE_AS: &str = "\u{E792}";
    pub const ROTATE: &str = "\u{E7AD}";
    pub const ROTATE_LEFT: &str = "\u{E845}";
    pub const TURN_OVER: &str = "\u{E895}";
    pub const EXTRACT: &str = "\u{E8DE}";
    pub const PAGE: &str = "\u{E7C3}";
    pub const JOIN: &str = "\u{E89A}";
    pub const EDIT: &str = "\u{E70F}";
    pub const TEXT: &str = "\u{E97E}";
    pub const CLIP: &str = "\u{E723}";
    pub const PICTURE: &str = "\u{EB9F}";
    pub const CUT: &str = "\u{E8C6}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PASTE: &str = "\u{E77F}";
    pub const LINK: &str = "\u{E71B}";
    pub const BOLD: &str = "\u{E8DD}";
    pub const ITALIC: &str = "\u{E8DB}";
    pub const ALIGN_LEFT: &str = "\u{E8E4}";
    pub const ALIGN_CENTER: &str = "\u{E8E3}";
    pub const ALIGN_RIGHT: &str = "\u{E8E2}";
    pub const ALIGN_JUSTIFY: &str = "\u{E700}";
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

pub fn paper(ctx: &egui::Context, brightness: u8) -> Color32 {
    if ctx.theme() == egui::Theme::Dark {
        Color32::from_gray(((u16::from(brightness) * 255 + 50) / 100) as u8)
    } else {
        Color32::WHITE
    }
}

pub fn strip(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(24, 27, 33) } else { Color32::from_gray(234) }
}

/// Keep the same switch available on the start page and in every document.
pub fn controls(ui: &mut Ui, settings: &mut crate::settings::Settings) -> bool {
    use egui::containers::menu::{MenuButton, MenuConfig};
    let dark = ui.visuals().dark_mode;
    let before = (settings.dark, settings.paper);
    let config = MenuConfig::default().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    let arrow = egui::Button::new(RichText::new(icon::DOWN).font(icon_font(11.0))).frame_when_inactive(false);
    let (menu, _) = MenuButton::from_button(arrow).config(config).ui(ui, |ui| {
        ui.set_min_width(214.);
        ui.label(RichText::new("Оформление").font(semibold(14.)));
        for (choice, label) in [(None, "Как в Windows"), (Some(false), "Светлая тема"), (Some(true), "Тёмная тема")]
        {
            if ui.selectable_label(settings.dark == choice, label).clicked() {
                settings.dark = choice;
            }
        }
        ui.separator();
        ui.add_enabled_ui(dark, |ui| {
            ui.label("Яркость страниц в тёмной теме");
            ui.spacing_mut().slider_width = 148.;
            ui.add(egui::Slider::new(&mut settings.paper, 50..=100).suffix(" %"));
            ui.label(RichText::new("100 % — исходные цвета").small().color(weak(ui)));
        });
    });
    menu.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Оформление"));
    menu.on_hover_text("Оформление и яркость страниц");

    let (rect, toggle) = ui.allocate_exact_size(Vec2::splat(28.), Sense::click());
    let hint = if dark { "Включить светлую тему" } else { "Включить тёмную тему" };
    toggle.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, hint));
    let fill = if toggle.hovered() { ui.visuals().widgets.hovered.weak_bg_fill } else { strip(ui) };
    let center = rect.center();
    let ink = ui.visuals().text_color();
    let painter = ui.painter();
    painter.rect_filled(rect, 5., fill);
    if dark {
        let stroke = Stroke::new(1.3, ink);
        painter.circle_stroke(center, 4., stroke);
        for i in 0..8 {
            let dir = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
            painter.line_segment([center + dir * 6., center + dir * 8.], stroke);
        }
    } else {
        painter.circle_filled(center, 7.5, ink);
        painter.circle_filled(center + vec2(3.2, -2.6), 6.7, fill);
    }
    if toggle.on_hover_text(hint).clicked() {
        settings.dark = Some(!dark);
    }
    if before.0 != settings.dark {
        let preference =
            settings.dark.map(egui::Theme::from_dark_mode).map(egui::ThemePreference::from).unwrap_or_default();
        ui.ctx().set_theme(preference);
    }
    before != (settings.dark, settings.paper)
}

fn visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let gray = Color32::from_gray;
    let (panel, window, line, text, hover, press) = if dark {
        let rgb = Color32::from_rgb;
        (rgb(35, 39, 46), rgb(43, 48, 57), rgb(61, 68, 80), rgb(230, 234, 241), rgb(52, 59, 70), rgb(66, 75, 90))
    } else {
        (gray(248), gray(255), gray(218), gray(32), gray(232), gray(220))
    };
    let radius = CornerRadius::same(5);
    v.panel_fill = panel;
    v.window_fill = window;
    v.window_stroke = Stroke::new(1.0, line);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = if dark { Color32::from_rgb(25, 29, 35) } else { gray(255) };
    v.faint_bg_color = hover;
    v.error_fg_color = if dark { Color32::from_rgb(0xFF, 0x9A, 0x8C) } else { Color32::from_rgb(0xB9, 0x28, 0x1B) };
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
    v.widgets.inactive.weak_bg_fill = if dark { Color32::from_rgb(47, 53, 63) } else { gray(236) };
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
    if ui.visuals().dark_mode { Color32::from_rgb(20, 23, 28) } else { Color32::from_gray(226) }
}

pub fn weak(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(163, 173, 189) } else { Color32::from_gray(105) }
}

/// Square button with an icon. The hint doubles as the accessible name.
pub fn icon_button(ui: &mut Ui, icon: &str, hint: &str, enabled: bool, selected: bool) -> Response {
    icon_button_sized(ui, icon, hint, enabled, selected, 32.0)
}

pub fn icon_button_sized(ui: &mut Ui, icon: &str, hint: &str, enabled: bool, selected: bool, size: f32) -> Response {
    icon_button_full(ui, icon, hint, enabled, selected, size, false)
}

/// `mirrored` swaps left and right: the icon font has no arrow that turns to the left.
pub fn icon_button_full(
    ui: &mut Ui,
    icon: &str,
    hint: &str,
    enabled: bool,
    selected: bool,
    size: f32,
    mirrored: bool,
) -> Response {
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
        let mut galley = ui.painter().layout_no_wrap(icon.to_owned(), icon_font(size * 0.5), color);
        let area = Align2::CENTER_CENTER.align_size_within_rect(galley.size(), rect);
        if mirrored {
            let width = galley.size().x;
            for placed in &mut Arc::make_mut(&mut galley).rows {
                let left = placed.pos.x;
                for vertex in &mut Arc::make_mut(&mut placed.row).visuals.mesh.vertices {
                    vertex.pos.x = width - 2.0 * left - vertex.pos.x;
                }
            }
        }
        ui.painter().galley(area.min, galley, color);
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

/// Makes fields, round and square boxes stand out on the plain background of a window.
pub fn form_style(ui: &mut Ui) {
    let line = if ui.visuals().dark_mode { Color32::from_gray(96) } else { Color32::from_gray(168) };
    ui.spacing_mut().icon_width = 16.0;
    let widgets = &mut ui.visuals_mut().widgets;
    for state in [&mut widgets.inactive, &mut widgets.hovered] {
        state.bg_stroke = Stroke::new(1.0, line);
        state.bg_fill = Color32::TRANSPARENT;
    }
}

/// Field for one line of text.
pub fn field<'t>(text: &'t mut String, hint: &str) -> egui::TextEdit<'t> {
    egui::TextEdit::singleline(text).hint_text(hint).align(Align2::LEFT_CENTER)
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
