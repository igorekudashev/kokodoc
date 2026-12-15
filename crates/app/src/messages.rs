//! Explanations of technical errors in plain language.

/// Translates an error of the engine; unknown errors are shown as they are.
pub fn explain(reason: &str) -> String {
    let windows = reason.split("Windows error ").nth(1).and_then(|s| s.trim_end_matches(')').parse::<u32>().ok());
    if let Some(code) = windows {
        let text = match code {
            2 | 3 => "Файл не найден. Возможно, его переместили или удалили.",
            5 => "Нет доступа к файлу: он защищён от записи или лежит в закрытой папке.",
            32 | 33 => "Файл занят другой программой. Закройте его там и повторите.",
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
        ("out of memory", "Не хватает памяти."),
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
    }
}
