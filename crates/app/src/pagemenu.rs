//! The menu of the right mouse button on a page.

use eframe::egui::{self, RichText, Ui};
use kokodoc_engine::pages::PageId;
use kokodoc_engine::pdf::Point;
use kokodoc_engine::session::PageLink;

use crate::commands::UiCommand;
use crate::theme::{self, icon};

/// What the pointer was on when the button was pressed.
#[derive(Clone, Debug, Default)]
pub struct Under {
    pub pdf: bool,
    pub word: bool,
    /// The page and the place on it; nothing between the pages.
    pub place: Option<(PageId, Point)>,
    pub link: Option<PageLink>,
    /// A paper clip: its position among the notes of the page, and the name of the file.
    pub file: Option<(usize, String)>,
    /// There is text at the place.
    pub text: bool,
    pub editing: Editing,
}

/// The same while the page is being edited.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Editing {
    #[default]
    No,
    /// The text that is being typed. `marked`: a part of it is selected.
    Typing {
        marked: bool,
    },
    /// A picture, which is chosen now.
    Picture,
    Elsewhere,
}

/// Shows the menu; returns what was chosen. `marked`: text is selected for copying.
pub fn show(ui: &mut Ui, under: &Under, marked: bool, page_number: Option<usize>) -> Option<UiCommand> {
    ui.set_min_width(270.0);
    let mut chosen = None;
    let mut item = |ui: &mut Ui, symbol: &str, text: &str, keys: &str, enabled: bool, command: UiCommand| {
        let button = egui::Button::new(theme::icon_text(ui, symbol, text)).shortcut_text(keys);
        if ui.add_enabled(enabled, button).clicked() {
            chosen = Some(command);
        }
    };
    if let Editing::Typing { marked } = under.editing {
        item(ui, icon::CUT, "Вырезать", "Ctrl+X", marked, UiCommand::Cut);
        item(ui, icon::COPY, "Копировать", "Ctrl+C", marked, UiCommand::Copy);
        item(ui, icon::PASTE, "Вставить", "Ctrl+V", true, UiCommand::Paste(None));
        item(ui, icon::SELECT, "Выделить всё", "Ctrl+A", true, UiCommand::SelectAll);
        return chosen;
    }
    if let Some(link) = &under.link {
        item(ui, icon::LINK, "Перейти по ссылке", "", true, UiCommand::Follow(link.clone()));
        if link.target.is_none() {
            item(ui, icon::COPY, "Копировать адрес ссылки", "", true, UiCommand::CopyText(link.uri.clone()));
        }
        ui.separator();
    }
    if let (Some((index, name)), Some((page, _))) = (&under.file, under.place) {
        let file = kokodoc_engine::attachments::FileChoice::OnPage(page, *index);
        item(ui, icon::SAVE, "Сохранить прикреплённый файл…", "", true, UiCommand::SaveFile(file, name.clone()));
        ui.separator();
    }
    if under.editing == Editing::Picture {
        item(ui, icon::PICTURE, "Заменить картинку…", "", true, UiCommand::ReplacePicture);
        item(ui, icon::DELETE, "Удалить картинку", "Delete", true, UiCommand::DeletePicture);
        ui.separator();
    }
    if under.editing == Editing::No {
        item(ui, icon::COPY, "Копировать", "Ctrl+C", marked, UiCommand::Copy);
        item(ui, icon::SELECT, "Выделить всё", "Ctrl+A", true, UiCommand::SelectAll);
        ui.separator();
    }
    let (Some((page, at)), Some(number)) = (under.place, page_number) else { return chosen };
    if under.text {
        item(ui, icon::EDIT, "Править этот текст", "", true, UiCommand::EditTextAt(page, at));
    }
    let add = if under.word {
        "Добавить надпись здесь"
    } else {
        "Добавить текст здесь"
    };
    item(ui, icon::TEXT, add, "", true, UiCommand::AddTextAt(page, at));
    item(ui, icon::PICTURE, "Добавить картинку здесь…", "", true, UiCommand::AddPictureAt(page, at));
    item(ui, icon::PASTE, "Вставить из буфера здесь", "", true, UiCommand::Paste(Some((page, at))));
    ui.separator();
    ui.label(RichText::new(format!("Страница {number}")).color(theme::weak(ui)));
    if !under.pdf {
        return chosen;
    }
    let whole = |command: UiCommand| UiCommand::OnPage(page, Box::new(command));
    item(ui, icon::ROTATE, "Повернуть вправо", "", true, whole(UiCommand::RotatePages(1)));
    item(ui, icon::EXTRACT, "Сохранить в новый файл…", "", true, whole(UiCommand::ExtractPages));
    item(ui, icon::DELETE, "Удалить", "", true, whole(UiCommand::DeletePages));
    chosen
}
