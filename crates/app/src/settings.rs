//! What the program remembers between two starts: recent files, the window and the side panel.
//!
//! It lies in the profile of the user, so the exe stays alone wherever it is, for example on the desktop. If nothing
//! can be written there, the program simply works without it.

use std::path::{Path, PathBuf};

use crate::sidebar::Panel;

const MAX_RECENT: usize = 12;

/// The folder for the settings and the crash log. `KOKODOC_HOME` names another one: tests must not touch what
/// belongs to the user.
pub fn folder() -> Option<PathBuf> {
    let own = std::env::var_os("KOKODOC_HOME").map(PathBuf::from);
    own.or_else(|| Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("kokodoc")))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// `None`: nothing is stored (tests).
    file: Option<PathBuf>,
    pub recent: Vec<PathBuf>,
    pub panel: Option<Panel>,
    /// No explicit preference yet: follow Windows.
    pub dark: Option<bool>,
    /// Display brightness in percent, only used in dark mode.
    pub paper: u8,
    /// Window size and whether it was maximised.
    pub window: Option<(f32, f32)>,
    pub maximized: bool,
}

impl Settings {
    pub fn in_memory() -> Self {
        Self {
            file: None,
            recent: Vec::new(),
            panel: Some(Panel::Pages),
            window: None,
            maximized: false,
            dark: None,
            paper: 80,
        }
    }

    pub fn load() -> Self {
        let file = folder().map(|folder| folder.join("settings.ini"));
        let mut settings = Self { file, ..Self::in_memory() };
        let text = settings.file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
        settings.parse(&text);
        settings
    }

    fn parse(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match (key.trim(), value.trim()) {
                ("recent", path) => self.recent.push(PathBuf::from(path)),
                ("panel", "pages") => self.panel = Some(Panel::Pages),
                ("panel", "contents") => self.panel = Some(Panel::Contents),
                ("panel", "files") => self.panel = Some(Panel::Files),
                ("panel", "none") => self.panel = None,
                ("theme", "light") => self.dark = Some(false),
                ("theme", "dark") => self.dark = Some(true),
                ("paper", value) => {
                    if let Ok(value) = value.parse::<u8>() {
                        self.paper = value.clamp(50, 100);
                    }
                }
                ("maximized", value) => self.maximized = value == "true",
                ("window", size) => {
                    let parts: Vec<f32> = size.split('x').filter_map(|v| v.parse().ok()).collect();
                    if let [w, h] = parts[..] {
                        self.window = Some((w.clamp(400.0, 10_000.0), h.clamp(300.0, 10_000.0)));
                    }
                }
                _ => {}
            }
        }
        self.recent.truncate(MAX_RECENT);
    }

    fn print(&self) -> String {
        let panel = match self.panel {
            Some(Panel::Contents) => "contents",
            Some(Panel::Files) => "files",
            Some(_) => "pages",
            None => "none",
        };
        let mut out = format!("panel={panel}\r\nmaximized={}\r\n", self.maximized);
        if let Some(dark) = self.dark {
            out += if dark { "theme=dark\r\n" } else { "theme=light\r\n" };
        }
        out += &format!("paper={}\r\n", self.paper);
        if let Some((w, h)) = self.window {
            out += &format!("window={w:.0}x{h:.0}\r\n");
        }
        for path in &self.recent {
            out += &format!("recent={}\r\n", path.display());
        }
        out
    }

    pub fn save(&self) {
        if let Some(file) = &self.file {
            let _ = file.parent().map(std::fs::create_dir_all);
            let _ = std::fs::write(file, self.print());
        }
    }

    /// Puts a file at the top of the list of recent files.
    pub fn remember(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_owned());
        self.recent.truncate(MAX_RECENT);
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_round_trip() {
        let mut settings = Settings::in_memory();
        settings.remember(Path::new(r"C:\Документы\отчёт = итог.pdf"));
        settings.remember(Path::new(r"D:\b.pdf"));
        settings.remember(Path::new(r"C:\Документы\отчёт = итог.pdf"));
        settings.panel = None;
        settings.dark = Some(true);
        settings.paper = 67;
        settings.window = Some((1200.0, 800.0));
        let mut read = Settings::in_memory();
        read.parse(&settings.print());
        assert_eq!(read, settings);
        assert_eq!(read.recent.len(), 2);
    }
}
