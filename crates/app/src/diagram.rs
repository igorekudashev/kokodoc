//! Native shape tools. Scrolling, zoom, page positions and tile scheduling belong to PageView.
use crate::{
    commands::UiCommand,
    edit::{bar::color_menu, type_keys},
    theme::{self, ACCENT, icon},
    tiles::{Lift, TileCache},
    typing::{Step, Typing},
    view::{PageView, ViewAction, quad_shape},
};
use eframe::egui::{
    self, Color32, CursorIcon, FontId, Key, Modifiers, Painter, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    vec2,
};
use kokodoc_engine::{
    pages::{PageId, PageKey, Thing},
    pdf::{Matrix, Point, Rect as Area},
    session::{Session, Status},
    vsdx::{Change, Kind, Scene, Shape},
};

type Selection = (PageId, u32);

struct LabelEdit {
    input: Typing<u32>,
    original: std::sync::Arc<Shape>,
    selecting: bool,
    caret_since: f64,
}

impl LabelEdit {
    fn changed(&self) -> bool {
        self.input.changed && !self.input.matches(self.original.text())
    }
    fn contains(&self, p: Point, pad: f32) -> bool {
        if self.input.lines().is_empty() {
            return self.original.text_bounds().expand(pad).contains(p);
        }
        self.input.lines().iter().any(|line| {
            let at = line.to_local(p);
            at.y >= line.descent - pad
                && at.y <= line.ascent + pad
                && at.x >= -pad
                && at.x <= line.edges.last().copied().unwrap_or_default() + pad
        })
    }

    fn pointer(&mut self, ui: &Ui, response: &Response, view: &PageView, status: &Status, at: Pos2) -> bool {
        let Some(i) = status.pages.index_of_id(self.input.page) else { return false };
        let p = view.locate_on(i, at);
        let hit = self.contains(p, 4. / view.zoom()) || self.input.is_empty() && self.original.frame().contains(p);
        if !(self.selecting || hit && response.contains_pointer()) {
            return false;
        }
        ui.ctx().set_cursor_icon(CursorIcon::Text);
        let (pressed, down, shift, time) =
            ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.modifiers.shift, i.time));
        if pressed && response.is_pointer_button_down_on() {
            self.selecting = true;
            self.input.place_caret(self.input.index_at(p), shift);
            self.caret_since = time;
        }
        if self.selecting {
            let pos = self.input.index_at(p);
            if response.triple_clicked() {
                self.input.select(self.input.line_at(pos));
            } else if response.double_clicked() {
                self.input.select(self.input.word_at(pos));
            } else if !pressed {
                self.input.place_caret(pos, true);
            }
            self.selecting = down;
            self.caret_since = time;
        }
        true
    }

    fn paint(&self, ui: &Ui, painter: &Painter, rect: Rect, zoom: f32) {
        let painter = painter.with_clip_rect(painter.clip_rect().intersect(rect));
        let [a, r, g, b] = self.original.fill.to_be_bytes();
        let dark = a > 128 && 3 * r as u16 + 6 * g as u16 + (b as u16) < 1300;
        let selection = if dark {
            Color32::from_rgba_unmultiplied(176, 224, 255, 125)
        } else {
            Color32::from_rgba_unmultiplied(52, 141, 255, 96)
        };
        for q in self.input.selection_shapes() {
            painter.add(quad_shape(rect, zoom, &q, selection));
        }
        if let Some((a, b)) = self.input.caret_shape() {
            let now = ui.input(|i| i.time);
            if ((now - self.caret_since) / 0.53) as i64 % 2 == 0 {
                let segment = [screen(rect, zoom, a), screen(rect, zoom, b)];
                painter.line_segment(segment, Stroke::new(3., Color32::from_white_alpha(205)));
                painter.line_segment(segment, Stroke::new(1.6, Color32::from_rgb(15, 54, 130)));
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
    }
}

#[derive(Clone, Copy)]
enum Handle {
    Move,
    Size,
    End(usize),
}
#[derive(Clone, Copy)]
struct Drag {
    handle: Handle,
    from: Point,
    to: Point,
    original: Area,
    active: bool,
}
impl Drag {
    fn delta(self) -> Point {
        Point::new(self.to.x - self.from.x, self.to.y - self.from.y)
    }
    fn frame(self) -> Area {
        let r = self.original;
        let delta = self.delta();
        Area::new(r.x0, r.y0, (r.x1 + delta.x).max(r.x0 + 6.), (r.y1 + delta.y).max(r.y0 + 6.))
    }
    fn matrix(self) -> Matrix {
        match self.handle {
            Handle::Move => Matrix::translate(self.delta().x, self.delta().y),
            Handle::Size => {
                let r = self.original;
                let next = self.frame();
                Matrix::translate(-r.x0, -r.y0)
                    .then(&Matrix::scale(next.width() / r.width(), next.height() / r.height()))
                    .then(&Matrix::translate(r.x0, r.y0))
            }
            Handle::End(_) => Matrix::IDENTITY,
        }
    }
}

#[derive(Default)]
pub(crate) struct DiagramEdit {
    selected: Option<Selection>,
    tool: Option<Kind>,
    start: Option<(PageId, Point)>,
    typing: Option<LabelEdit>,
    version: u64,
    keys_taken: bool,
    drag: Option<Drag>,
    menu: Option<(PageId, Point)>,
    hover: Option<Selection>,
    pending_lift: Option<Lift>,
}

fn screen(rect: Rect, zoom: f32, p: Point) -> Pos2 {
    rect.min + vec2(p.x, p.y) * zoom
}
fn area(rect: Rect, zoom: f32, r: Area) -> Rect {
    Rect::from_min_max(screen(rect, zoom, Point::new(r.x0, r.y0)), screen(rect, zoom, Point::new(r.x1, r.y1)))
}
fn swatch(ui: &mut Ui, color: u32, hint: &str) -> Option<u32> {
    let [_, r, g, b] = color.to_be_bytes();
    color_menu(ui, [r, g, b], hint).map(|[r, g, b]| u32::from_be_bytes([255, r, g, b]))
}

fn tool_button(ui: &mut Ui, kind: Kind, title: &str, active: bool) -> bool {
    let (r, response) = ui.allocate_exact_size(vec2(33., 32.), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    let painter = ui.painter();
    if active || response.hovered() {
        painter.rect_filled(
            r,
            5.,
            if active { ui.visuals().selection.bg_fill } else { ui.visuals().widgets.hovered.weak_bg_fill },
        );
    }
    let ink = if active { ACCENT } else { ui.visuals().text_color() };
    let stroke = Stroke::new(1.6, ink);
    let b = Rect::from_center_size(r.center(), vec2(19., 14.));
    match kind {
        Kind::Process | Kind::Terminator => {
            painter.rect_stroke(b, if kind == Kind::Process { 1. } else { 7. }, stroke, StrokeKind::Middle);
        }
        Kind::Decision => {
            painter.add(egui::Shape::closed_line(
                vec![
                    r.center_top() + vec2(0., 6.),
                    b.right_center(),
                    r.center_bottom() - vec2(0., 6.),
                    b.left_center(),
                ],
                stroke,
            ));
        }
        Kind::Ellipse => {
            painter.circle_stroke(b.center(), 8., stroke);
        }
        Kind::Data => {
            painter.add(egui::Shape::closed_line(
                vec![b.left_top() + vec2(4., 0.), b.right_top(), b.right_bottom() - vec2(4., 0.), b.left_bottom()],
                stroke,
            ));
        }
        Kind::Arrow => painter.arrow(b.left_bottom(), b.right_top() - b.left_bottom(), stroke),
        Kind::Line => {
            painter.line_segment([b.left_bottom(), b.right_top()], stroke);
        }
        _ => {}
    }
    response.on_hover_text(title).clicked()
}

fn shape(session: &Session, status: &Status, which: Selection) -> Option<std::sync::Arc<Shape>> {
    let entry = status.pages.entries.get(status.pages.index_of_id(which.0)?)?;
    session.diagram(entry.key)?.get(which.1)
}

// Attach to the closest side so the arrowhead stays visible.
fn anchor(scene: &Scene, p: Point, toward: Point, except: Option<u32>, zoom: f32) -> (Point, Option<u32>) {
    let target = scene.hit(p, 5. / zoom).filter(|s| Some(s.id) != except && !s.is_line());
    let Some(s) = target else { return (p, None) };
    let b = s.frame();
    let center = b.center();
    let (dx, dy) = (toward.x - center.x, toward.y - center.y);
    let point = if dx.abs() * b.height() > dy.abs() * b.width() {
        Point::new(if dx > 0. { b.x1 } else { b.x0 }, center.y)
    } else {
        Point::new(center.x, if dy > 0. { b.y1 } else { b.y0 })
    };
    (point, Some(s.id))
}

fn draw_connection(
    painter: &Painter,
    rect: Rect,
    zoom: f32,
    scene: &Scene,
    line: &Shape,
    moved: (u32, Matrix),
    paper: Color32,
) {
    let (id, map) = moved;
    let route = line.connected_route(scene, id, map);
    let points = route.iter().map(|&p| screen(rect, zoom, p)).collect::<Vec<_>>();
    let n = points.len();
    let [a, r, g, b] = line.line.to_be_bytes();
    let dim = |v| (u16::from(v) * u16::from(paper.r()) / 255) as u8;
    let ink = Color32::from_rgba_unmultiplied(dim(r), dim(g), dim(b), a);
    let width = (line.weight * zoom).max(0.65);
    for (end, arrow) in line.arrows.iter().enumerate() {
        if *arrow {
            let (to, from) = if end == 0 { (points[0], points[1]) } else { (points[n - 1], points[n - 2]) };
            let v = (from - to).normalized() * ((line.weight * 3. + 4.) * zoom).min(from.distance(to) * 0.7);
            let side = v.rot90() * 0.38;
            painter.add(egui::Shape::convex_polygon(vec![to, to + v + side, to + v - side], ink, Stroke::NONE));
        }
    }
    painter.add(egui::Shape::line(points, Stroke::new(width, ink)));
    if !line.text().is_empty() && line.font().size * zoom > 3. {
        let delta = |i: usize| vec2(route[i].x - line.route[i].x, route[i].y - line.route[i].y);
        let at = screen(rect, zoom, line.text_bounds().center()) + (delta(0) + delta(n - 1)) * (0.5 * zoom);
        let text = painter.layout_no_wrap(
            line.text().to_owned(),
            FontId::proportional((line.font().size * zoom).min(80.)),
            Color32::BLACK,
        );
        let r = Rect::from_center_size(at, text.size());
        painter.rect_filled(r.expand(1.), 0., paper);
        painter.galley(r.min, text, Color32::BLACK);
    }
}

impl DiagramEdit {
    pub fn is_typing(&self) -> bool {
        self.typing.is_some()
    }
    pub fn has_changes(&self) -> bool {
        self.typing.as_ref().is_some_and(LabelEdit::changed)
    }
    pub fn can_travel(&self, forward: bool) -> bool {
        self.typing.as_ref().is_some_and(|t| t.input.can_travel(forward))
    }
    pub fn travel(&mut self, forward: bool) {
        if let Some(t) = &mut self.typing {
            t.input.travel(forward);
        }
    }
    pub fn finish(&mut self, session: &Session) {
        if let Some(t) = self.typing.take() {
            self.selected = Some((t.input.page, t.original.root));
            if t.changed() {
                session.change_diagram(t.input.page, Change::Label { id: t.input.target, text: t.input.text() });
            } else {
                session.finish_draft(false);
            }
        }
        if self.drag.take().is_some_and(|d| d.active) {
            session.lift_shape(None);
        }
        self.start = None;
    }
    pub fn reset(&mut self, session: &Session) {
        self.finish(session);
        *self = Self { version: self.version, ..Self::default() };
    }
    fn style(&mut self, session: &Session, page: PageId, change: Change) {
        session.change_diagram(page, change);
        // Font and paint changes publish a new page. Redraw any uncommitted text on top.
        if let Some(t) = &mut self.typing {
            t.input.prepare();
        }
    }
    pub fn picture(&self, session: &Session, status: &Status) -> Option<(PageId, PageKey, usize)> {
        let (page, id) = self.selected?;
        let key = status.pages.entries[status.pages.index_of_id(page)?].key;
        session.diagram(key)?.shape(id)?.picture().then_some((page, key, id as usize))
    }
    fn type_label(&mut self, session: &Session, status: &Status, which: Selection) {
        let Some(s) = shape(session, status, which).filter(|s| !s.picture()) else { return };
        self.finish(session);
        self.selected = Some(which);
        self.typing = Some(LabelEdit {
            input: Typing::label(which.0, &s, self.version),
            original: s,
            selecting: false,
            caret_since: 0.,
        });
    }
    pub fn added(&mut self, session: &Session, status: &Status, page: PageId, id: u32) {
        self.selected = Some((page, id));
        if let Some(s) = shape(session, status, (page, id))
            && s.kind == Some(Kind::Text)
            && s.text().is_empty()
        {
            self.type_label(session, status, (page, id));
        }
    }
    pub fn edit_at(&mut self, session: &Session, status: &Status, page: PageId, at: Point) {
        if let Some(i) = status.pages.index_of_id(page)
            && let Some(scene) = session.diagram(status.pages.entries[i].key)
            && let Some(s) = scene.hit(at, 2.)
        {
            let label = scene.label_at(s.id, at).unwrap_or(s);
            self.type_label(session, status, (page, label.id));
        }
    }
    fn tool(&mut self, session: &Session, kind: Kind) {
        self.finish(session);
        self.selected = None;
        self.tool = (self.tool != Some(kind)).then_some(kind);
    }

    fn palette(&mut self, ui: &mut Ui, session: &Session, commands: &mut Vec<UiCommand>) {
        for (kind, title) in [
            (Kind::Process, "Процесс"),
            (Kind::Decision, "Решение"),
            (Kind::Terminator, "Начало или конец"),
            (Kind::Data, "Данные"),
            (Kind::Ellipse, "Овал"),
            (Kind::Line, "Линия"),
            (Kind::Arrow, "Стрелка"),
        ] {
            if tool_button(ui, kind, title, self.tool == Some(kind)) {
                self.tool(session, kind);
            }
        }
        if theme::icon_button(ui, icon::TEXT, "Добавить текст", true, self.tool == Some(Kind::Text)).clicked()
        {
            self.tool(session, Kind::Text);
        }
        if theme::icon_button(ui, icon::PICTURE, "Добавить картинку", true, false).clicked() {
            commands.push(UiCommand::AddPicture);
        }
    }

    pub fn bar(&mut self, ui: &mut Ui, session: &Session, status: &Status, commands: &mut Vec<UiCommand>) {
        ui.spacing_mut().item_spacing.x = 3.;
        if ui.available_width() < 830. && self.selected.is_some() {
            ui.menu_button("Вставка", |ui| {
                ui.horizontal(|ui| self.palette(ui, session, commands));
            });
        } else {
            self.palette(ui, session, commands);
        }
        theme::divider(ui);
        let Some(((page, id), s)) = self.selected.and_then(|t| Some((t, shape(session, status, t)?))) else {
            let hint = match self.tool {
                Some(Kind::Line | Kind::Arrow) if self.start.is_some() => "Укажите конец линии",
                Some(Kind::Line | Kind::Arrow) => "Соедините две фигуры мышью или укажите две точки",
                Some(_) => "Щёлкните на листе для вставки",
                None => "Выберите фигуру или щёлкните по надписи для правки",
            };
            ui.label(egui::RichText::new(hint).color(theme::weak(ui)));
            return;
        };
        if s.root == id && theme::icon_button(ui, icon::DELETE, "Удалить фигуру (Delete)", true, false).clicked()
        {
            self.reset(session);
            session.change_diagram(page, Change::Delete(id));
            return;
        }
        if s.root == id
            && !s.is_line()
            && !s.group
            && theme::icon_button(ui, icon::ROTATE, "Повернуть на 90°", true, false).clicked()
        {
            self.style(session, page, Change::Rotate { id });
        }
        if s.picture() {
            if ui.button("Заменить картинку…").clicked() {
                commands.push(UiCommand::ReplacePicture);
            }
            return;
        }
        if self.typing.is_some() {
            if ui.button("Готово").on_hover_text("Завершить правку (Esc)").clicked() {
                self.finish(session);
            }
        } else if ui.button("Текст").on_hover_text("Править надпись (F2)").clicked() {
            self.type_label(session, status, (page, id));
        }
        let mut font = s.font().clone();
        if ui.available_width() > 485. {
            egui::ComboBox::from_id_salt("diagram-font").width(118.).selected_text(&font.name).show_ui(ui, |ui| {
                if let Some(fonts) = kokodoc_engine::pdf::sysfont::system_fonts_if_ready() {
                    for family in fonts.families() {
                        ui.selectable_value(&mut font.name, family.to_owned(), family);
                    }
                }
            });
        }
        ui.add(egui::DragValue::new(&mut font.size).range(1.0..=500.).speed(0.2).max_decimals(1))
            .on_hover_text("Размер шрифта");
        if theme::icon_button(ui, icon::BOLD, "Полужирный", true, font.bold).clicked() {
            font.bold = !font.bold;
        }
        if theme::icon_button(ui, icon::ITALIC, "Курсив", true, font.italic).clicked() {
            font.italic = !font.italic;
        }
        if let Some(c) = swatch(ui, font.color, "Цвет текста") {
            font.color = c;
        }
        if font != *s.font() {
            self.style(session, page, Change::Font { id, font });
        }
        theme::divider(ui);
        for (align, symbol, hint) in [
            (0, icon::ALIGN_LEFT, "По левому краю"),
            (1, icon::ALIGN_CENTER, "По центру"),
            (2, icon::ALIGN_RIGHT, "По правому краю"),
        ] {
            if theme::icon_button_sized(ui, symbol, hint, true, s.alignment() == align, 30.).clicked()
                && s.alignment() != align
            {
                self.style(session, page, Change::Align { id, align });
            }
        }
        theme::divider(ui);
        for (fill, current, title) in [(true, s.fill, "Заливка"), (false, s.line, "Контур")] {
            if fill && s.is_line() {
                continue;
            }
            if ui.available_width() > 155. {
                ui.label(title);
            }
            if let Some(color) = swatch(ui, current, title) {
                self.style(session, page, Change::Paint { id, fill, color });
            }
        }
    }
    pub fn end_frame(&mut self, ctx: &egui::Context) {
        self.keys_taken = ctx.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ctx);
    }
    pub fn keyboard(&mut self, ui: &Ui, session: &Session, status: &Status) {
        if let Some(t) = &mut self.typing
            && let Some(draft) = session.draft()
        {
            t.input.receive(&draft);
        }
        if self.keys_taken || ui.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ui.ctx()) {
            return;
        }
        let key = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        if let Some(t) = &mut self.typing {
            let command = |key| ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, key));
            if key(Key::F2) {
                t.input.select(0..usize::MAX);
                t.caret_since = ui.input(|i| i.time);
            }
            let (bold, italic) = (command(Key::B), command(Key::I));
            let finish = command(Key::Enter);
            if type_keys(ui, &mut t.input, &mut t.caret_since) || finish {
                self.finish(session);
            } else if (bold || italic)
                && let Some((page, id)) = self.selected
                && let Some(s) = shape(session, status, (page, id))
            {
                let mut font = s.font().clone();
                font.bold ^= bold;
                font.italic ^= italic;
                self.style(session, page, Change::Font { id, font });
            }
            return;
        }
        if key(Key::Escape) {
            self.reset(session);
            return;
        }
        let Some((page, id)) = self.selected else { return };
        if shape(session, status, (page, id)).is_none() {
            self.selected = None;
            return;
        }
        if key(Key::Delete) {
            self.reset(session);
            session.change_diagram(page, Change::Delete(id));
        } else if key(Key::F2) || key(Key::Enter) {
            self.type_label(session, status, (page, id));
        } else if ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
            && let Some(s) = shape(session, status, (page, id))
        {
            ui.ctx().copy_text(s.text().to_owned());
        }
    }

    pub fn pointer(&mut self, ui: &Ui, response: &Response, view: &PageView, session: &Session, status: &Status) {
        self.hover = None;
        let (pressed, released, down, at) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
            )
        });
        let Some(at) = at else { return };
        let zoom = view.zoom();
        // A completed drag still positions the last painted layer while new tiles arrive.
        if pressed {
            self.pending_lift = None;
        }
        if let Some(mut drag) = self.drag
            && let Some((page, id)) = self.selected
            && let Some(i) = status.pages.index_of_id(page)
        {
            let entry = status.pages.entries[i];
            drag.to = view.locate_on(i, at);
            if !drag.active && drag.delta().x.hypot(drag.delta().y) * zoom > 3. {
                drag.active = true;
                if !matches!(drag.handle, Handle::End(_)) {
                    session.lift_shape(Some((page, id)));
                }
            }
            self.drag = Some(drag);
            if released || !down {
                if drag.active {
                    self.pending_lift = self.lift(status);
                    let command = match drag.handle {
                        Handle::Move => Change::Move { id, delta: drag.delta() },
                        Handle::Size => Change::Resize { id, frame: drag.frame() },
                        Handle::End(end) => {
                            let Some(scene) = session.diagram(entry.key) else { return };
                            let (at, target) = anchor(&scene, drag.to, drag.from, Some(id), zoom);
                            Change::Endpoint { id, end, at, target }
                        }
                    };
                    session.change_diagram(page, command);
                } else if let Some(scene) = session.diagram(entry.key)
                    && let Some(s) =
                        scene.label_at(id, drag.to).or_else(|| scene.shape(id).filter(|_| response.double_clicked()))
                {
                    self.type_label(session, status, (page, s.id));
                    if !response.double_clicked()
                        && let Some(t) = &mut self.typing
                    {
                        // PageText skips explicit line breaks. The editable text includes them.
                        let pos = crate::selection::caret_at(s.text_layout(), drag.to);
                        let pos = s
                            .text()
                            .chars()
                            .enumerate()
                            .filter(|(_, c)| *c != '\n')
                            .nth(pos)
                            .map_or_else(|| s.text().chars().count(), |(i, _)| i);
                        t.input.place_caret(pos, false);
                    }
                }
                self.drag = None;
            }
            return;
        }
        if let Some(t) = &mut self.typing
            && t.pointer(ui, response, view, status, at)
        {
            return;
        }
        if !response.contains_pointer() {
            return;
        }
        if pressed || response.secondary_clicked() {
            self.finish_text(session);
        }
        let Some((i, p)) = view.locate_drop(at) else { return };
        let entry = status.pages.entries[i];
        let page = entry.id;
        let Some(scene) = session.diagram(entry.key) else { return };
        let hit = scene.hit(p, 4. / zoom);
        self.hover = hit.map(|s| (page, s.id));
        if response.secondary_clicked() {
            self.reset(session);
            self.selected = hit.map(|s| (page, s.id));
            self.menu = Some((page, p));
            return;
        }
        if let Some(kind) = self.tool {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            if matches!(kind, Kind::Arrow | Kind::Line) {
                if let Some((first, a)) = self.start
                    && first == page
                    && (pressed || released && (a.x - p.x).hypot(a.y - p.y) * zoom > 4.)
                {
                    let (start, one) = anchor(&scene, a, p, None, zoom);
                    let (end, two) = anchor(&scene, p, a, one, zoom);
                    session.change_diagram(
                        page,
                        Change::Connect { start, end, targets: [one, two], arrow: kind == Kind::Arrow },
                    );
                    self.tool = None;
                    self.start = None;
                } else if pressed {
                    self.start = Some((page, p));
                }
            } else if pressed {
                session.change_diagram(page, Change::Add { kind, at: p, text: String::new() });
                self.tool = None;
            }
            return;
        }
        let mut handle = Handle::Move;
        let mut target = hit;
        if let Some((selected, id)) = self.selected
            && selected == page
            && let Some(s) = scene.shape(id)
        {
            if s.can_resize() && area(view.page_rect(i), zoom, s.frame()).right_bottom().distance(at) < 9. {
                handle = Handle::Size;
                target = Some(s);
            } else if s.is_line() {
                for (end, point) in [s.route[0], *s.route.last().unwrap()].into_iter().enumerate() {
                    if screen(view.page_rect(i), zoom, point).distance(at) < 9. {
                        handle = Handle::End(end);
                        target = Some(s);
                    }
                }
            }
        }
        if let Some(s) = target {
            ui.ctx().set_cursor_icon(match handle {
                Handle::Size => CursorIcon::ResizeNwSe,
                Handle::End(_) => CursorIcon::Crosshair,
                Handle::Move if scene.label_at(s.id, p).is_some() => CursorIcon::Text,
                _ => CursorIcon::Grab,
            });
        }
        if pressed && response.is_pointer_button_down_on() {
            self.selected = target.map(|s| (page, s.id));
            self.drag = target.map(|s| Drag { handle, from: p, to: p, original: s.frame(), active: false });
        }
    }
    fn finish_text(&mut self, session: &Session) {
        if self.typing.is_some() {
            self.finish(session);
        }
    }
    pub fn lift(&self, status: &Status) -> Option<Lift> {
        if let Some(d) = self.drag.filter(|d| d.active && !matches!(d.handle, Handle::End(_)))
            && let Some((page, id)) = self.selected
        {
            let original = status.pages.entries[status.pages.index_of_id(page)?].key;
            Some(Lift { original, thing: Thing::Diagram(id), place: d.matrix() })
        } else {
            self.pending_lift
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        response: &Response,
        painter: &Painter,
        view: &PageView,
        session: &Session,
        status: &Status,
        cache: &TileCache,
        actions: &mut Vec<ViewAction>,
    ) {
        let zoom = view.zoom();
        let pointer = ui.input(|i| i.pointer.hover_pos());
        if let Some(t) = &mut self.typing
            && let Some(version) = t.input.next_version()
        {
            self.version = version;
            t.caret_since = ui.input(|i| i.time);
            session.preview_label(t.input.page, t.input.target, t.input.text(), version);
        }
        if let Some((page, p)) = self.start
            && let Some(at) = pointer
            && let Some(i) = status.pages.index_of_id(page)
        {
            let a = screen(view.page_rect(i), zoom, p);
            painter.line_segment([a, at], Stroke::new(2., ACCENT));
            painter.circle_filled(a, 4., ACCENT);
        }
        for which in [self.hover.filter(|t| Some(*t) != self.selected && self.drag.is_none()), self.selected]
            .into_iter()
            .flatten()
        {
            let Some(i) = status.pages.index_of_id(which.0) else { continue };
            let Some(s) = shape(session, status, which) else { continue };
            let rect = view.page_rect(i);
            let chosen = self.selected == Some(which);
            let drag = self.drag.filter(|d| d.active && chosen);
            let matrix = drag.map_or(Matrix::IDENTITY, Drag::matrix);
            if chosen && let Some(lift) = self.lift(status) {
                let key = status.pages.entries[i].key;
                if cache.shows_lift(which.0, lift)
                    && let Some(scene) = session.diagram(key)
                {
                    // After release the new scene already contains the moved endpoints.
                    let map = if lift.original == key { lift.place } else { Matrix::IDENTITY };
                    for line in scene.connections(which.1) {
                        draw_connection(painter, rect, zoom, &scene, line, (which.1, map), cache.paper);
                    }
                } else if !session.diagram_pending() {
                    self.pending_lift = None;
                }
            }
            let frame = area(rect, zoom, matrix.apply_rect(&s.frame()));
            let stroke =
                Stroke::new(if chosen { 1.8 } else { 1. }, if chosen { ACCENT } else { ACCENT.gamma_multiply(0.65) });
            let dot = |p| {
                painter.circle(p, 4.5, Color32::WHITE, stroke);
            };
            if chosen && let Some(t) = &self.typing {
                if !s.is_line() {
                    painter.rect_stroke(frame.expand(1.), 1., stroke, StrokeKind::Outside);
                }
                t.paint(ui, painter, rect, zoom);
            } else if s.is_line() {
                let mut points = s.route.iter().map(|&p| screen(rect, zoom, matrix.apply(p))).collect::<Vec<_>>();
                let last = points.len() - 1;
                if let Some(Drag { handle: Handle::End(end), to, .. }) = drag {
                    points[end * last] = screen(rect, zoom, to);
                }
                if chosen {
                    dot(points[0]);
                    dot(points[last]);
                }
                painter.add(egui::Shape::line(points, stroke));
            } else {
                painter.rect_stroke(frame.expand(1.), 1., stroke, StrokeKind::Outside);
                if chosen && s.can_resize() {
                    dot(frame.right_bottom());
                }
            }
        }
        response.context_menu(|ui| {
            if let Some(t) = &mut self.typing {
                let marked = t.input.has_selection();
                let under = crate::pagemenu::Under {
                    editing: crate::pagemenu::Editing::Typing { marked },
                    ..Default::default()
                };
                match crate::pagemenu::show(ui, &under, marked, None) {
                    Some(cmd @ (UiCommand::Cut | UiCommand::Copy)) => {
                        ui.ctx().copy_text(t.input.selected_text());
                        if cmd == UiCommand::Cut {
                            t.input.delete(Step::Char, false, ui.input(|i| i.time));
                        }
                    }
                    Some(UiCommand::SelectAll) => t.input.select(0..usize::MAX),
                    Some(UiCommand::Paste(_)) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                    _ => {}
                }
                return;
            }
            let Some((page, at)) = self.menu else { return };
            if let Some((_, id)) = self.selected {
                if self.picture(session, status).is_some() {
                    if ui.button("Заменить картинку…").clicked() {
                        actions.push(ViewAction::Command(UiCommand::ReplacePicture));
                        ui.close();
                    }
                } else if ui.button("Править текст   F2").clicked() {
                    self.type_label(session, status, (page, id));
                    ui.close();
                }
                if ui.button("Удалить фигуру   Delete").clicked() {
                    self.reset(session);
                    session.change_diagram(page, Change::Delete(id));
                    ui.close();
                }
                ui.separator();
            }
            if ui.button("Добавить текст").clicked() {
                actions.push(ViewAction::Command(UiCommand::AddTextAt(page, at)));
                ui.close();
            }
            if ui.button("Добавить картинку…").clicked() {
                actions.push(ViewAction::Command(UiCommand::AddPictureAt(page, at)));
                ui.close();
            }
            if ui.button("Вставить    Ctrl+V").clicked() {
                actions.push(ViewAction::Command(UiCommand::Paste(Some((page, at)))));
                ui.close();
            }
        });
    }
}
