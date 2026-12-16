//! What happens after a mistake in the program itself.
//!
//! Every panic is described in `crash.log` next to the settings. Usually it costs one command or one
//! frame and the program goes on (see [`kokodoc_engine::safety`]). If the window cannot go on, copies of all
//! documents with unsaved changes are written first.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::Duration;

use kokodoc_engine::safety::is_guarded;
use kokodoc_engine::session::unsaved;

use crate::settings;

const MAX_LOG: u64 = 1 << 20;
/// Time for writing the copy of one document, and of all of them.
const PATIENCE: Duration = Duration::from_secs(60);
const TOTAL_PATIENCE: Duration = Duration::from_secs(180);

/// Starts watching for panics. Has to be called on the thread of the window.
pub fn watch() {
    let window = std::thread::current().id();
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(&info.to_string());
        default(info);
        if std::thread::current().id() == window && !is_guarded() {
            give_up();
        }
    }));
}

fn log_file() -> Option<PathBuf> {
    Some(settings::folder()?.join("crash.log"))
}

fn log(text: &str) {
    let Some(path) = log_file() else { return };
    let _ = path.parent().map(std::fs::create_dir_all);
    let is_long = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG);
    let mut options = std::fs::OpenOptions::new();
    let file = options.create(true).append(!is_long).write(true).truncate(is_long).open(path);
    if let Ok(mut file) = file {
        let thread = std::thread::current();
        let _ = write!(
            file,
            "kokodoc {}, thread {}\r\n{text}\r\n\r\n",
            env!("CARGO_PKG_VERSION"),
            thread.name().unwrap_or("?")
        );
    }
}

/// Ends the program. Before that, documents with unsaved changes go to new files, and the user is told where.
pub fn give_up() -> ! {
    // This thread may be holding a lock that the copies need, so another one makes them.
    let (done, copies) = channel();
    std::thread::spawn(move || done.send(write_copies()));
    let copies = copies.recv_timeout(TOTAL_PATIENCE);
    let mut text = "Внутренняя ошибка: программа не может работать дальше.".to_owned();
    match copies {
        Ok(copies) => {
            let (written, lost): (Vec<_>, Vec<_>) = copies.into_iter().partition(|c| c.file.is_some());
            if !written.is_empty() {
                text += "\n\nДокументы с несохранёнными изменениями записаны в новые файлы:";
                written.iter().filter_map(|c| c.file.as_ref()).for_each(|f| text += &format!("\n{}", f.display()));
            }
            if !lost.is_empty() {
                text += "\n\nНе удалось записать изменения в документах:";
                lost.iter().for_each(|c| text += &format!("\n{}", c.name));
            }
        }
        Err(_) => text += "\n\nНесохранённые изменения записать не удалось.",
    }
    if let Some(file) = log_file() {
        text += &format!("\n\nПодробности об ошибке:\n{}", file.display());
    }
    show_message(&text);
    std::process::exit(1)
}

struct Copy {
    name: String,
    file: Option<PathBuf>,
}

fn write_copies() -> Vec<Copy> {
    let write = |document: &kokodoc_engine::session::Unsaved| {
        let original = document.path();
        let name = |path: &Path| path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = original.as_deref().map_or_else(|| "Новый документ".to_owned(), name);
        let beside = original.as_deref().and_then(Path::parent).map(Path::to_owned);
        let documents = std::env::var_os("USERPROFILE").map(|home| Path::new(&home).join("Documents"));
        let folders = [beside, documents.filter(|d| d.is_dir()), Some(std::env::temp_dir())];
        let file = folders.into_iter().flatten().find_map(|folder| {
            let extension = if original.as_deref().is_some_and(kokodoc_engine::docx::is_docx) {
                "docx"
            } else if original.as_deref().is_some_and(kokodoc_engine::vsdx::is_vsdx) {
                "vsdx"
            } else {
                "pdf"
            };
            let file = free_name(&folder, &name, extension);
            document.write_copy(&file, PATIENCE).ok().map(|()| file)
        });
        Copy { name, file }
    };
    unsaved().iter().map(write).collect()
}

/// "Отчёт (восстановлено).pdf" or, if there is one already, "Отчёт (восстановлено 2).pdf".
fn free_name(folder: &Path, name: &str, extension: &str) -> PathBuf {
    let number = |n: usize| if n == 1 { String::new() } else { format!(" {n}") };
    let file = |n: usize| folder.join(format!("{name} (восстановлено{}).{extension}", number(n)));
    (1..1000).map(file).find(|file| !file.exists()).unwrap_or_else(|| file(1000))
}

/// A window of Windows itself, for when there is no other.
pub fn show_message(text: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    const ERROR_ICON: u32 = 0x10;
    const ABOVE_OTHER_WINDOWS: u32 = 0x4_0000;
    unsafe { MessageBoxW(0, wide(text).as_ptr(), wide("kokodoc").as_ptr(), ERROR_ICON | ABOVE_OTHER_WINDOWS) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_do_not_replace_files() {
        let folder = std::env::temp_dir().join("kokodoc-names");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let first = free_name(&folder, "Отчёт", "pdf");
        assert!(first.ends_with("Отчёт (восстановлено).pdf"));
        std::fs::write(&first, "").unwrap();
        assert!(free_name(&folder, "Отчёт", "pdf").ends_with("Отчёт (восстановлено 2).pdf"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
