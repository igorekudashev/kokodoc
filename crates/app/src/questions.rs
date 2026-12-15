//! Small windows that ask the user something. One at a time; the document behind them is not available.

use eframe::egui::{self, Button, Context, Key, Label, RichText, TextEdit, Ui, vec2};
use koko_engine::edits::Insertion;

use crate::theme::{self, ACCENT};

/// `tab` is the number of the document's session.
pub enum Question {
    OpenUrl(String),
    /// Unsaved changes when a document is closed.
    Close {
        tab: u64,
        name: String,
    },
    /// Saving would invalidate an electronic signature.
    Signed {
        tab: u64,
        name: String,
    },
    /// A file that is being inserted is encrypted.
    Password {
        tab: u64,
        insertion: Insertion,
        file: usize,
        wrong: bool,
        text: String,
    },
}

/// What the user chose.
pub enum Answer {
    OpenUrl(String),
    SaveAndClose(u64),
    CloseWithoutSaving(u64),
    SaveAnyway(u64),
    SaveCopy(u64),
    Insert(u64, Insertion),
    Cancel,
}

impl Question {
    /// Shows the question; returns the answer once there is one.
    pub fn show(&mut self, ctx: &Context) -> Option<Answer> {
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(20.0);
        let modal = egui::Modal::new(egui::Id::unique("question")).frame(frame).show(ctx, |ui| {
            ui.set_width(430.0);
            match self {
                Self::OpenUrl(url) => {
                    title(ui, "Открыть ссылку в браузере?");
                    ui.add(Label::new(&*url).wrap());
                    match buttons(ui, &["Открыть", "Отмена"])? {
                        0 => Some(Answer::OpenUrl(std::mem::take(url))),
                        _ => Some(Answer::Cancel),
                    }
                }
                Self::Close { tab, name } => {
                    title(ui, "Сохранить изменения?");
                    note(ui, &format!("В документе «{name}» есть несохранённые изменения."));
                    match buttons(ui, &["Сохранить", "Не сохранять", "Отмена"])? {
                        0 => Some(Answer::SaveAndClose(*tab)),
                        1 => Some(Answer::CloseWithoutSaving(*tab)),
                        _ => Some(Answer::Cancel),
                    }
                }
                Self::Signed { tab, name } => {
                    title(ui, "Документ подписан");
                    note(
                        ui,
                        &format!(
                            "В «{name}» есть электронная подпись. Если сохранить изменения в этот же файл, подпись \
                             перестанет быть действительной."
                        ),
                    );
                    match buttons(ui, &["Сохранить копию…", "Сохранить всё равно", "Отмена"])?
                    {
                        0 => Some(Answer::SaveCopy(*tab)),
                        1 => Some(Answer::SaveAnyway(*tab)),
                        _ => Some(Answer::Cancel),
                    }
                }
                Self::Password { tab, insertion, file, wrong, text } => {
                    title(ui, "Файл защищён паролем");
                    let path = &insertion.files[*file].path;
                    note(ui, &path.file_name().unwrap_or_default().to_string_lossy());
                    let field =
                        ui.add(TextEdit::singleline(text).password(true).hint_text("Пароль").desired_width(260.0));
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if ui.memory(|m| m.focused().is_none()) {
                        field.request_focus();
                    }
                    if *wrong {
                        ui.colored_label(ui.visuals().error_fg_color, "Пароль не подошёл");
                    }
                    match buttons(ui, &["Вставить", "Отмена"]).or(enter.then_some(0))? {
                        0 => {
                            insertion.files[*file].password = Some(std::mem::take(text));
                            Some(Answer::Insert(*tab, insertion.clone()))
                        }
                        _ => Some(Answer::Cancel),
                    }
                }
            }
        });
        let closed = modal.should_close();
        modal.inner.or(closed.then_some(Answer::Cancel))
    }
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::semibold(16.0)));
    ui.add_space(4.0);
}

fn note(ui: &mut Ui, text: &str) {
    ui.add(Label::new(RichText::new(text).color(theme::weak(ui))).wrap());
    ui.add_space(4.0);
}

/// A row of buttons, the recommended one first; Enter chooses it. Returns the number of the chosen one.
fn buttons(ui: &mut Ui, labels: &[&str]) -> Option<usize> {
    ui.add_space(8.0);
    let mut chosen = None;
    ui.horizontal(|ui| {
        for (i, label) in labels.iter().enumerate() {
            let button = if i == 0 {
                Button::new(RichText::new(*label).color(egui::Color32::WHITE)).fill(ACCENT)
            } else {
                Button::new(*label)
            };
            if ui.add(button.min_size(vec2(0.0, 30.0))).clicked() {
                chosen = Some(i);
            }
        }
    });
    let typing = ui.ctx().text_edit_focused();
    if chosen.is_none() && !typing && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
        chosen = Some(0);
    }
    chosen
}
