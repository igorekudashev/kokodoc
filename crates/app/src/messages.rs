//! Explanations of technical errors in plain language.

use kokodoc_engine::session::Action;

/// "1 страница", "2 страницы", "5 страниц".
pub fn page_count(n: usize) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => "страница",
        (2..=4, r) if !(12..=14).contains(&r) => "страницы",
        _ => "страниц",
    };
    format!("{n} {word}")
}

/// "812 байт", "14 КБ", "3,2 МБ".
pub fn file_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["КБ", "МБ", "ГБ"];
    if bytes < 1024 {
        return format!("{bytes} байт");
    }
    let (mut size, mut unit) = (bytes as f64 / 1024.0, 0);
    while size >= 999.5 && unit + 1 < UNITS.len() {
        (size, unit) = (size / 1024.0, unit + 1);
    }
    let digits = usize::from(size < 9.95);
    format!("{size:.digits$} {}", UNITS[unit]).replace('.', ",")
}

/// Name of a step in the history: "Отменить: …".
pub fn step(action: Action) -> &'static str {
    match action {
        Action::Diagram => "изменение схемы",
        Action::DeletePages => "удаление страниц",
        Action::MovePages => "перемещение страниц",
        Action::RotatePages => "поворот страниц",
        Action::InsertPages => "вставка страниц",
        Action::AddText => "новый текст",
        Action::EditText => "правка текста",
        Action::AddPicture => "новая картинка",
        Action::ChangePicture => "изменение картинки",
        Action::DeletePicture => "удаление картинки",
        Action::FillForm => "заполнение формы",
        Action::AttachFiles => "прикрепление файла",
        Action::DetachFile => "удаление прикреплённого файла",
        Action::Save | Action::SaveAs | Action::Extract | Action::SaveFile => "запись файла",
        Action::Print => "печать",
        Action::Travel => "отмена и возврат",
    }
}

/// What is going on while the user waits.
pub fn progress(action: Action) -> &'static str {
    match action {
        Action::Extract => "Страницы записываются в новый файл",
        Action::SaveFile => "Файл записывается на диск",
        _ => "Документ сохраняется",
    }
}

/// What has not worked.
pub fn failure(action: Action) -> &'static str {
    match action {
        Action::Diagram => "Схема не изменена",
        Action::DeletePages => "Страницы не удалены",
        Action::MovePages => "Страницы не перемещены",
        Action::RotatePages => "Страницы не повёрнуты",
        Action::InsertPages => "Страницы не вставлены",
        Action::AddText | Action::EditText => "Текст не изменён",
        Action::AddPicture => "Картинка не добавлена",
        Action::ChangePicture => "Картинка не изменена",
        Action::DeletePicture => "Картинка не удалена",
        Action::FillForm => "Поле не заполнено",
        Action::AttachFiles => "Файл не прикреплён",
        Action::DetachFile => "Прикреплённый файл не удалён",
        Action::SaveFile => "Файл не сохранён",
        Action::Print => "Документ не напечатан",
        Action::Save | Action::SaveAs => "Документ не сохранён",
        Action::Extract => "Страницы не извлечены",
        Action::Travel => "Шаг не отменён",
    }
}

/// Translates an error of the engine; unknown errors are shown as they are.
pub fn explain(reason: &str) -> String {
    // "name.pdf: reason": the name is kept, only the reason is translated.
    if let Some((name, rest)) = reason.split_once(": ")
        && std::path::Path::new(name).extension().is_some_and(|e| e.len() <= 5)
    {
        return format!("{name}: {}", explain(rest));
    }
    let windows = reason.split("Windows error ").nth(1).and_then(|s| s.trim_end_matches(')').parse::<u32>().ok());
    if let Some(code) = windows.filter(|_| reason.contains("print")) {
        return format!("Принтер недоступен (ошибка Windows {code}). Проверьте, включён ли он.");
    }
    if let Some(code) = windows {
        let text = match code {
            2 | 3 => "Файл не найден. Возможно, его переместили или удалили.",
            5 => "Нет доступа к файлу: он защищён от записи или лежит в закрытой папке.",
            32 | 33 => "Файл занят другой программой, или его страницы вставлены в документ, который ещё не сохранён.",
            39 | 112 => "На диске закончилось место.",
            21 | 1005 | 1006 | 1117 | 55 | 64 | 121 => "Диск или сетевая папка не отвечает.",
            _ => return format!("Ошибка Windows {code} при работе с файлом."),
        };
        return text.to_owned();
    }
    let known = [
        ("invalid Word document", "Не удалось прочитать DOCX. Проверьте формат и целостность документа."),
        ("invalid Word edit", "Не удалось применить правку в DOCX."),
        ("Word part too large", "Объём распакованных данных DOCX слишком велик."),
        ("expected a .docx file", "Выберите файл с расширением .docx."),
        ("unsupported Word picture", "Выберите картинку PNG, JPEG, BMP, GIF, TIFF или WebP."),
        ("unsupported Word operation", "Для документа Word это действие недоступно."),
        ("cannot write Word archive", "Не удалось записать файл DOCX."),
        ("invalid Visio diagram", "Не удалось прочитать схему VSDX. Проверьте формат и целостность файла."),
        ("invalid Visio shape edit", "Не удалось изменить фигуру."),
        ("Visio part too large", "Объём распакованных данных VSDX слишком велик."),
        ("expected a .vsdx file", "Выберите файл с расширением .vsdx."),
        ("unsupported Visio picture", "Для схемы выберите картинку PNG, JPEG, BMP, GIF, TIFF или WebP."),
        ("unsupported Visio operation", "Для схемы это действие недоступно."),
        ("cannot write Visio archive", "Не удалось записать файл VSDX."),
        ("internal error", "Внутренняя ошибка программы. Повторите действие; если не поможет, сохраните документ."),
        ("changed by another program", "Файл изменила другая программа. Сохраните документ под новым именем."),
        ("saving was cancelled", "Сохранение отменено."),
        ("the document has no pages", "В документе нет ни одной страницы."),
        ("at least one page has to remain", "В документе должна остаться хотя бы одна страница."),
        ("does not have all pages", "Файл повреждён так, что при записи потерялись бы страницы."),
        ("too damaged to be changed", "Файл повреждён слишком сильно, чтобы его править."),
        ("out of memory", "Не хватает памяти."),
        ("unknown image file format", "Это не PDF и не картинка известного вида."),
        ("the picture is damaged", "Картинка повреждена."),
        ("too large to be attached", "Файл слишком большой: прикрепить можно файлы до 1 ГБ."),
        ("attached file is missing", "Содержимого этого файла в документе нет."),
        ("degenerate transform", "Страница устроена так, что её нельзя править."),
        ("cannot recognize", "Это не PDF или файл сильно повреждён."),
        ("no objects found", "Это не PDF или файл сильно повреждён."),
        ("cannot find", "Файл повреждён: в нём не хватает важных частей."),
    ];
    match known.iter().find(|(key, _)| reason.contains(key)) {
        Some((_, text)) => (*text).to_owned(),
        None => format!("Подробности: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_explained() {
        assert!(explain("cannot open file (Windows error 2)").contains("не найден"));
        assert!(explain("cannot write file (Windows error 112)").contains("место"));
        assert!(explain("cannot open printer (Windows error 5)").contains("Принтер"));
        assert!(explain("something odd").contains("something odd"));
        // Errors of inserted files begin with the name of the file.
        assert!(explain("отчёт.pdf: cannot open file (Windows error 5)").starts_with("отчёт.pdf: Нет доступа"));
    }

    #[test]
    fn file_sizes_are_short() {
        let sizes = [0, 812, 1024, 14_500, 1_048_000, 3_400_000, 5 << 30].map(file_size);
        assert_eq!(sizes, ["0 байт", "812 байт", "1,0 КБ", "14 КБ", "1,0 МБ", "3,2 МБ", "5,0 ГБ"]);
    }

    #[test]
    fn pages_are_counted_in_russian() {
        let counts = [1, 2, 5, 11, 12, 21, 104, 111].map(page_count);
        let expected = [
            "1 страница",
            "2 страницы",
            "5 страниц",
            "11 страниц",
            "12 страниц",
            "21 страница",
            "104 страницы",
            "111 страниц",
        ];
        assert_eq!(counts, expected);
    }
}
