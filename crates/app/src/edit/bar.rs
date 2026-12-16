//! The bar with the tools of the editing mode and the properties of what is chosen.

use std::collections::HashSet;

use eframe::egui::{
    self, Button, Color32, Key, Label, Layout, PopupCloseBehavior, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui,
    containers::menu::{MenuButton, MenuConfig},
    vec2,
};
use kokodoc_engine::content::Align;
use kokodoc_engine::objects::Grouping;
use kokodoc_engine::pdf::sysfont::{SystemFonts, system_fonts_if_ready};
use kokodoc_engine::pdf::{Matrix, Point};
use kokodoc_engine::session::Session;

use super::EditMode;
use crate::commands::UiCommand;
use crate::theme::{self, ACCENT, icon};
use crate::typing::{Attributes, StyleChange, Typing};

/// Menus that stay open while something in them is being used.
fn lasting_menu(button: Button) -> MenuButton {
    MenuButton::from_button(button).config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
}

impl EditMode {
    /// Tools and properties of what is chosen.
    pub fn bar(&mut self, ui: &mut Ui, session: &Session, commands: &mut Vec<UiCommand>) {
        let now = ui.input(|i| i.time);
        ui.spacing_mut().item_spacing.x = 3.0;
        let narrow = ui.available_width() < 760.0;
        let tool = |ui: &mut Ui, symbol: &str, name: &str, hint: &str, on: bool| {
            if narrow {
                return theme::icon_button_sized(ui, symbol, name, true, on, 30.0).on_hover_text(hint).clicked();
            }
            ui.add(Button::new(theme::icon_text(ui, symbol, name)).selected(on)).on_hover_text(hint).clicked()
        };
        if tool(ui, icon::TEXT, "Текст", "Добавить текст: щёлкните место на странице", self.adding_text)
        {
            self.finish(session);
            self.picture = None;
            self.adding_text = !self.adding_text;
        }
        if tool(ui, icon::PICTURE, "Картинка", "Добавить картинку из файла", false) {
            self.finish(session);
            commands.push(UiCommand::AddPicture);
        }
        theme::divider(ui);
        if self.picture.is_some() {
            self.picture_bar(ui, session, commands);
        } else if self.typing.is_some() || self.adding_text {
            self.text_bar(ui, session, now, narrow);
        } else {
            ui.label("Править:");
            for (grouping, name, hint) in [
                (Grouping::Paragraphs, "абзацы", "Слова переносятся на следующую строку"),
                (Grouping::Lines, "строки", "Каждая строка сама по себе"),
            ] {
                if ui.selectable_label(self.grouping == grouping, name).on_hover_text(hint).clicked() {
                    self.grouping = grouping;
                }
            }
            theme::divider(ui);
            let tip = if narrow {
                "Ctrl + щелчок по строкам"
            } else {
                "Ctrl + щелчок по строкам объединяет их в абзац"
            };
            ui.add(Label::new(RichText::new(tip).color(theme::weak(ui))).truncate()).on_hover_text(
                "Щёлкните текст или картинку для правки. С Ctrl можно добавлять и убирать отдельные строки.",
            );
        }
    }

    fn picture_bar(&mut self, ui: &mut Ui, session: &Session, commands: &mut Vec<UiCommand>) {
        if ui.button("Заменить…").clicked() {
            commands.push(UiCommand::ReplacePicture);
        }
        let matrix = self.picture.as_ref().map(|p| p.matrix).unwrap_or_default();
        for (mirrored, quarter, hint) in [(true, -1.0f32, "Повернуть влево"), (false, 1.0, "Повернуть вправо")]
        {
            if theme::icon_button_full(ui, icon::ROTATE, hint, true, false, 30.0, mirrored).clicked() {
                let c = matrix.apply(Point::new(0.5, 0.5));
                // A quarter of a turn around the middle, y points down.
                let turn = Matrix::new(0.0, quarter, -quarter, 0.0, 0.0, 0.0);
                let around = Matrix::translate(-c.x, -c.y).then(&turn).then(&Matrix::translate(c.x, c.y));
                self.place_picture(session, matrix.then(&around));
            }
        }
        if theme::icon_button_sized(ui, icon::DELETE, "Удалить картинку (Delete)", true, false, 30.0).clicked()
            && let Some(chosen) = self.picture.take()
        {
            session.remove_picture(chosen.page, chosen.key, chosen.index);
        }
    }

    fn text_bar(&mut self, ui: &mut Ui, session: &Session, now: f64, narrow: bool) {
        let attributes = self.typing.as_ref().map_or_else(|| self.style.clone(), Typing::attributes);
        let mut change = self.font_menu(ui, &attributes, if narrow { 110.0 } else { 170.0 });

        let mut size = attributes.size;
        let field = egui::DragValue::new(&mut size).range(1.0..=1000.0).speed(0.2).max_decimals(1);
        if ui.add(field).on_hover_text("Размер шрифта").changed() {
            change = Some(StyleChange::Size(size));
        }
        for (symbol, on, hint, make) in [
            (icon::BOLD, attributes.bold, "Полужирный (Ctrl+B)", StyleChange::Bold as fn(bool) -> StyleChange),
            (icon::ITALIC, attributes.italic, "Курсив (Ctrl+I)", StyleChange::Italic),
        ] {
            if theme::icon_button_sized(ui, symbol, hint, true, on, 30.0).clicked() {
                change = Some(make(!on));
            }
        }
        if let Some(color) = color_menu(ui, attributes.color, "Цвет текста") {
            change = Some(StyleChange::Color(color));
        }
        if let Some(change) = change {
            match &mut self.typing {
                Some(typing) => {
                    typing.change_style(&change, now);
                    if typing.is_new() {
                        change.apply(&mut self.style);
                    }
                }
                None => change.apply(&mut self.style),
            }
        }

        let Some(typing) = &mut self.typing else { return };
        theme::divider(ui);
        for (align, symbol, hint) in [
            (Align::Left, icon::ALIGN_LEFT, "По левому краю"),
            (Align::Center, icon::ALIGN_CENTER, "По центру"),
            (Align::Right, icon::ALIGN_RIGHT, "По правому краю"),
            (Align::Justify, icon::ALIGN_JUSTIFY, "По ширине"),
        ] {
            let enabled = align != Align::Justify || typing.shape().wraps;
            if theme::icon_button_sized(ui, symbol, hint, enabled, typing.shape().align == align, 30.0).clicked() {
                typing.align(align, now);
            }
        }
        theme::divider(ui);
        if theme::icon_button_sized(ui, icon::DELETE, "Удалить весь этот текст", true, false, 30.0).clicked()
        {
            typing.clear(now);
            self.finish(session);
            return;
        }
        if ui.button("Готово").on_hover_text("Закончить правку (Esc)").clicked() {
            self.finish(session);
            return;
        }
        let note = if let Some(problem) = &typing.problem {
            Some(crate::messages::explain(problem))
        } else if !typing.missing.is_empty() {
            let missing: HashSet<char> = typing.missing.iter().copied().collect();
            Some(format!("Ни в одном шрифте нет знака {}", missing.iter().collect::<String>()))
        } else {
            self.row_note.map(str::to_owned)
        };
        if let Some(note) = note {
            let text = RichText::new(&note).color(ui.visuals().error_fg_color);
            ui.add(Label::new(text).truncate()).on_hover_text(note);
        } else if !typing.changed
            && let Some(rows) = &self.rows
        {
            let tip = "Ctrl + щелчок добавляет или убирает строку";
            let label = if matches!(typing.target, kokodoc_engine::objects::TextTarget::Lines { .. }) {
                format!("Выбрано строк: {}", rows.ids.len())
            } else {
                tip.to_owned()
            };
            ui.add(Label::new(RichText::new(label).color(theme::weak(ui))).truncate()).on_hover_text(tip);
        }
    }

    fn font_menu(&mut self, ui: &mut Ui, attributes: &Attributes, width: f32) -> Option<StyleChange> {
        let Some(fonts) = system_fonts_if_ready() else {
            ui.add_enabled(false, Button::new("Шрифты загружаются…"));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            return None;
        };
        let name = if attributes.family.is_empty() { "Шрифт" } else { &attributes.family };
        let button = Button::new(name).truncate().min_size(vec2(width, 28.0));
        let mut chosen = None;
        let menu = ui.allocate_ui(vec2(width, 28.0), |ui| {
            ui.set_width(width);
            lasting_menu(button).ui(ui, |ui| chosen = font_list(ui, fonts, &mut self.font_filter, &attributes.family))
        });
        let (response, opened) = menu.inner;
        if opened.is_none() {
            self.font_filter.clear();
        }
        response.on_hover_text("Шрифт");
        chosen.map(StyleChange::Family)
    }
}

/// A field for a part of the name and the families that contain it.
fn font_list(ui: &mut Ui, fonts: &SystemFonts, filter: &mut String, current: &str) -> Option<String> {
    const ROW: f32 = 26.0;
    ui.set_width(250.0);
    let field = ui.add(theme::field(filter, "Найти шрифт").desired_width(236.0));
    // Before asking for the focus again: that would hide that Enter was pressed.
    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    if ui.memory(|m| m.focused().is_none()) {
        field.request_focus();
    }
    let wanted = filter.to_lowercase();
    let families: Vec<&str> = fonts.families().into_iter().filter(|f| f.to_lowercase().contains(&wanted)).collect();
    let mut chosen = families.first().filter(|_| enter).copied();
    let list = ScrollArea::vertical().max_height(320.0).auto_shrink(false);
    list.show_rows(ui, ROW, families.len(), |ui, rows| {
        ui.with_layout(Layout::top_down_justified(egui::Align::LEFT), |ui| {
            for family in &families[rows] {
                let button = Button::selectable(*family == current, *family).truncate();
                if ui.add(button.min_size(vec2(0.0, ROW))).clicked() {
                    chosen = Some(*family);
                }
            }
        });
    });
    if chosen.is_some() {
        ui.close();
    }
    chosen.map(str::to_owned)
}

const COLORS: [[u8; 3]; 16] = [
    [0, 0, 0],
    [68, 68, 68],
    [128, 128, 128],
    [192, 192, 192],
    [255, 255, 255],
    [192, 0, 0],
    [230, 30, 30],
    [240, 130, 0],
    [250, 200, 0],
    [60, 150, 60],
    [0, 100, 60],
    [0, 150, 170],
    [30, 100, 200],
    [20, 50, 130],
    [110, 50, 160],
    [200, 40, 130],
];

pub(crate) fn color_menu(ui: &mut Ui, current: [u8; 3], hint: &str) -> Option<[u8; 3]> {
    let mut chosen = None;
    let (response, _) = lasting_menu(Button::new("").min_size(vec2(30.0, 28.0))).ui(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        for row in COLORS.chunks(8) {
            ui.horizontal(|ui| {
                for color in row {
                    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    let [r, g, b] = *color;
                    let edge =
                        if *color == current { Stroke::new(2.0, ACCENT) } else { Stroke::new(1.0, Color32::GRAY) };
                    ui.painter().rect(rect.shrink(1.0), 4.0, Color32::from_rgb(r, g, b), edge, StrokeKind::Inside);
                    if response.clicked() {
                        chosen = Some(*color);
                        ui.close();
                    }
                }
            });
        }
        ui.separator();
        let [r, g, b] = current;
        let mut picked = Color32::from_rgb(r, g, b);
        ui.spacing_mut().slider_width = 220.0;
        if egui::color_picker::color_picker_color32(ui, &mut picked, egui::color_picker::Alpha::Opaque) {
            chosen = Some([picked.r(), picked.g(), picked.b()]);
        }
    });
    let [r, g, b] = current;
    ui.painter().rect(
        Rect::from_center_size(response.rect.center(), vec2(16.0, 16.0)),
        3.0,
        Color32::from_rgb(r, g, b),
        Stroke::new(1.0, Color32::GRAY),
        StrokeKind::Outside,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, hint));
    response.on_hover_text(hint);
    chosen
}
