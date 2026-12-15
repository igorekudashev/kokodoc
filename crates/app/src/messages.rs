//! Explanations of technical errors in plain language.

use koko_engine::session::Action;

/// "1 страница", "2 страницы", "5 страниц".
pub fn page_count(n: usize) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => "страница",
        (2..=4, r) if !(12..=14).contains(&r) => "страницы",
        _ => "страниц",
    };
    format!("{n} {word}")
}

/// Name of a step in the history: "Отменить: …".
pub fn step(action: Action) -> &'static str {
    match action {
        Action::DeletePages => "удаление страниц",
        Action::MovePages => "перемещение страниц",
        Action::RotatePages => "поворот страниц",
        Action::InsertPages => "вставка страниц",
        Action::AddText => "новый текст",
        Action::EditText => "правка текста",
        Action::AddPicture => "новая картинка",
        Action::ChangePicture => "изменение картинки",
        Action::DeletePicture => "удаление картинки",
        Action::Save | Action::SaveAs | Action::Extract => "запись файла",
    }
}

/// What is going on while the user waits.
pub fn progress(action: Action) -> &'static str {
    match action {
        Action::Extract => "Страницы записываются в новый файл",
        _ => "Документ сохраняется",
    }
}

/// What has not worked.
pub fn failure(action: Action) -> &'static str {
    match action {
        Action::DeletePages => "Страницы не удалены",
        Action::MovePages => "Страницы не перемещены",
        Action::RotatePages => "Страницы не повёрнуты",
        Action::InsertPages => "Страницы не вставлены",
        Action::AddText | Action::EditText => "Текст не изменён",
        Action::AddPicture => "Картинка не добавлена",
        Action::ChangePicture => "Картинка не изменена",
        Action::DeletePicture => "Картинка не удалена",
        Action::Save | Action::SaveAs => "Документ не сохранён",
        Action::Extract => "Страницы не извлечены",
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
        ("changed by another program", "Файл изменила другая программа. Сохраните документ под новым именем."),
        ("saving was cancelled", "Сохранение отменено."),
        ("the document has no pages", "В документе нет ни одной страницы."),
        ("at least one page has to remain", "В документе должна остаться хотя бы одна страница."),
        ("too damaged to be changed", "Файл повреждён слишком сильно, чтобы его править."),
        ("out of memory", "Не хватает памяти."),
        ("unknown image file format", "Это не PDF и не картинка известного вида."),
        ("the picture is damaged", "Картинка повреждена."),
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
        assert!(explain("something odd").contains("something odd"));
        // Errors of inserted files begin with the name of the file.
        assert!(explain("отчёт.pdf: cannot open file (Windows error 5)").starts_with("отчёт.pdf: Нет доступа"));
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
