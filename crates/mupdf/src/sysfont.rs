//! Fonts installed in Windows.
//!
//! Used in two places: MuPDF asks for fonts that a PDF names but does not contain (the `kkr_*`
//! callbacks), and the editor looks for a font for new or changed text. Only the small descriptive
//! tables of every file are read, so building the index takes a fraction of a second; it happens once,
//! on first use.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::ffi::kk_font_match;

#[derive(Clone, Debug)]
pub struct Face {
    pub path: PathBuf,
    /// Number of the face inside a font collection (.ttc).
    pub index: u32,
    pub family: String,
    pub style: String,
    pub full_name: String,
    pub postscript_name: String,
    /// 400 regular, 700 bold.
    pub weight: u16,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub serif: bool,
    /// The licence flags of the font allow embedding it into documents.
    pub embeddable: bool,
}

pub struct SystemFonts {
    faces: Vec<Face>,
    /// Normalised PostScript, full and "family + style" names.
    by_name: HashMap<String, usize>,
    by_family: HashMap<String, Vec<usize>>,
}

static FONTS: OnceLock<SystemFonts> = OnceLock::new();

/// The index of installed fonts. The first call reads all font files, which takes a moment.
pub fn system_fonts() -> &'static SystemFonts {
    FONTS.get_or_init(SystemFonts::scan)
}

/// The index if it has been read already; for threads that must not wait.
pub fn system_fonts_if_ready() -> Option<&'static SystemFonts> {
    FONTS.get()
}

/// Lower-case letters and digits only: "Times New Roman" and "TimesNewRoman" become equal.
fn normalize(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Removes the six-letter subset tag: "ABCDEF+Arial" -> "Arial".
pub fn strip_subset_tag(name: &str) -> &str {
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => name,
    }
}

/// Splits a font name into a normalised family and style flags: "Arial-BoldItalicMT" -> ("arial", true, true).
fn split_style(name: &str) -> (String, bool, bool) {
    let mut base = normalize(name);
    let (mut bold, mut italic) = (false, false);
    loop {
        let before = base.len();
        for (suffix, b, i) in [
            ("psmt", false, false),
            ("mt", false, false),
            ("ps", false, false),
            ("regular", false, false),
            ("roman", false, false),
            ("normal", false, false),
            ("bold", true, false),
            ("italic", false, true),
            ("oblique", false, true),
        ] {
            // "Times New Roman" must keep its last word.
            if suffix == "roman" && base == "timesnewroman" {
                continue;
            }
            if base.len() > suffix.len() && base.ends_with(suffix) {
                base.truncate(base.len() - suffix.len());
                bold |= b;
                italic |= i;
            }
        }
        if base.len() == before {
            return (base, bold, italic);
        }
    }
}

impl SystemFonts {
    fn scan() -> Self {
        let mut dirs = Vec::new();
        if let Some(root) = std::env::var_os("SystemRoot") {
            dirs.push(Path::new(&root).join("Fonts"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(Path::new(&local).join(r"Microsoft\Windows\Fonts"));
        }
        let mut faces = Vec::new();
        for entry in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
            if matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                read_faces(&path, &mut faces);
            }
        }
        Self::from_faces(faces)
    }

    fn from_faces(mut faces: Vec<Face>) -> Self {
        faces.sort_by(|a, b| (&a.family, a.weight, a.italic, &a.path).cmp(&(&b.family, b.weight, b.italic, &b.path)));
        let mut by_name = HashMap::new();
        let mut by_family: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in faces.iter().enumerate() {
            for key in [&f.postscript_name, &f.full_name, &format!("{}{}", f.family, f.style)] {
                by_name.entry(normalize(key)).or_insert(i);
            }
            by_family.entry(normalize(&f.family)).or_default().push(i);
        }
        Self { faces, by_name, by_family }
    }

    pub fn faces(&self) -> &[Face] {
        &self.faces
    }

    /// Sorted family names without duplicates.
    pub fn families(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.faces.iter().map(|f| f.family.as_str()).collect();
        names.dedup();
        names
    }

    /// Finds a face by the exact PostScript or full name from a PDF.
    pub fn find_exact(&self, name: &str) -> Option<&Face> {
        self.by_name.get(&normalize(strip_subset_tag(name))).map(|&i| &self.faces[i])
    }

    /// The face of a family that is closest to the requested style.
    pub fn find_in_family(&self, family: &str, bold: bool, italic: bool) -> Option<&Face> {
        let list = self.by_family.get(&normalize(family))?;
        let target = if bold { 700 } else { 400 };
        list.iter()
            .map(|&i| &self.faces[i])
            .min_by_key(|f| (f.bold != bold, f.italic != italic, (i32::from(f.weight) - target).abs(), f.style.len()))
    }

    /// Finds a face by a font name from a PDF: first the exact name, then the family with the style.
    pub fn find(&self, name: &str, bold: bool, italic: bool) -> Option<&Face> {
        let name = strip_subset_tag(name);
        let (family, name_bold, name_italic) = split_style(name);
        let (bold, italic) = (bold || name_bold, italic || name_italic);
        if let Some(face) = self.find_exact(name)
            && face.bold >= bold
            && face.italic >= italic
        {
            return Some(face);
        }
        self.find_in_family(&family, bold, italic)
    }

    /// A widely available font of the same general look. Used when the original font is not installed.
    pub fn find_similar(&self, serif: bool, mono: bool, bold: bool, italic: bool) -> Option<&Face> {
        let families: &[&str] = match (mono, serif) {
            (true, _) => &["Courier New", "Consolas"],
            (_, true) => &["Times New Roman", "Cambria", "Georgia"],
            _ => &["Arial", "Segoe UI", "Calibri"],
        };
        families.iter().find_map(|f| self.find_in_family(f, bold, italic)).or_else(|| self.faces.first())
    }
}

// ---- font file parsing ----

fn read_faces(path: &Path, out: &mut Vec<Face>) {
    let Ok(mut file) = File::open(path) else { return };
    let Some(header) = read_at(&mut file, 0, 12) else { return };
    if &header[..4] == b"ttcf" {
        let count = be32(&header, 8).min(64);
        let Some(offsets) = read_at(&mut file, 12, count as usize * 4) else { return };
        for i in 0..count {
            out.extend(read_face(&mut file, path, u64::from(be32(&offsets, i as usize * 4)), i));
        }
    } else {
        out.extend(read_face(&mut file, path, 0, 0));
    }
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0; len];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn be16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_be_bytes([s[0], s[1]]))
}

fn be32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_face(file: &mut File, path: &Path, offset: u64, index: u32) -> Option<Face> {
    let header = read_at(file, offset, 12)?;
    let count = be16(&header, 4) as usize;
    let directory = read_at(file, offset + 12, count * 16)?;
    let mut table = |tag: &[u8; 4], limit: usize| -> Option<Vec<u8>> {
        let record = directory.as_chunks::<16>().0.iter().find(|r| &r[..4] == tag)?;
        read_at(file, u64::from(be32(record, 8)), (be32(record, 12) as usize).min(limit))
    };

    let names = parse_names(&table(b"name", 1 << 20)?);
    let name = |id: u16| names.get(&id).cloned();
    let family = name(1).or_else(|| name(16))?;
    let style = name(2).or_else(|| name(17)).unwrap_or_default();
    let full_name = name(4).unwrap_or_else(|| format!("{family} {style}"));
    let postscript_name = name(6).unwrap_or_else(|| full_name.clone());

    let os2 = table(b"OS/2", 96).unwrap_or_default();
    let head = table(b"head", 54).unwrap_or_default();
    let post = table(b"post", 32).unwrap_or_default();
    let mac_style = be16(&head, 44);
    let selection = be16(&os2, 62);
    let weight = if os2.is_empty() { 400 } else { be16(&os2, 4) };
    // PANOSE: family kind 2 is "Latin text", serif styles 2..=10 have serifs.
    let panose = os2.get(32..42).unwrap_or(&[0; 10]);
    Some(Face {
        path: path.to_owned(),
        index,
        family,
        style,
        full_name,
        postscript_name,
        weight,
        bold: mac_style & 1 != 0 || selection & 0x20 != 0 || weight >= 700,
        italic: mac_style & 2 != 0 || selection & 1 != 0,
        mono: be32(&post, 12) != 0,
        serif: panose[0] == 2 && (2..=10).contains(&panose[1]),
        embeddable: be16(&os2, 8) & 0xF != 2,
    })
}

/// Reads the Windows Unicode names, preferring US English.
fn parse_names(table: &[u8]) -> HashMap<u16, String> {
    let count = be16(table, 2) as usize;
    let storage = be16(table, 4) as usize;
    let mut names: HashMap<u16, (bool, String)> = HashMap::new();
    for i in 0..count {
        let r = 6 + i * 12;
        let (platform, encoding, language) = (be16(table, r), be16(table, r + 2), be16(table, r + 4));
        let (id, len, start) = (be16(table, r + 6), be16(table, r + 8) as usize, be16(table, r + 10) as usize);
        if platform != 3 || !matches!(encoding, 0 | 1 | 10) || id > 17 {
            continue;
        }
        let Some(raw) = table.get(storage + start..storage + start + len) else { continue };
        let units: Vec<u16> = raw.as_chunks().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        let english = language == 0x409;
        let entry = names.entry(id).or_insert_with(|| (false, String::new()));
        if entry.1.is_empty() || (english && !entry.0) {
            *entry = (english, String::from_utf16_lossy(&units));
        }
    }
    names.into_iter().filter(|(_, (_, s))| !s.is_empty()).map(|(id, (_, s))| (id, s)).collect()
}

// ---- callbacks for MuPDF ----

fn fill_match(face: Option<&Face>, out: *mut kk_font_match) -> i32 {
    let Some((face, path)) = face.and_then(|f| Some((f, f.path.to_str()?))) else { return 0 };
    let out = unsafe { &mut *out };
    if path.len() >= out.path.len() {
        return 0;
    }
    for (dst, src) in out.path.iter_mut().zip(path.bytes().chain([0])) {
        *dst = src as c_char;
    }
    out.index = face.index as i32;
    out.is_bold = face.bold as i32;
    out.is_italic = face.italic as i32;
    1
}

/// MuPDF asks for a font by its PDF name. With `exact` the metrics must match: the file gives no widths.
#[unsafe(no_mangle)]
extern "C" fn kkr_find_font(name: *const c_char, bold: i32, italic: i32, exact: i32, out: *mut kk_font_match) -> i32 {
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    let fonts = system_fonts();
    let face =
        fonts.find_exact(&name).or_else(|| if exact != 0 { None } else { fonts.find(&name, bold != 0, italic != 0) });
    fill_match(face, out)
}

/// Fonts for the four Adobe character collections, in order of preference.
fn cjk_families(ordering: i32, serif: bool) -> &'static [&'static str] {
    match (ordering, serif) {
        (0, true) => &["MingLiU", "PMingLiU", "MingLiU-ExtB", "Microsoft JhengHei"],
        (0, false) => &["Microsoft JhengHei", "MingLiU", "MingLiU-ExtB"],
        (1, true) => &["SimSun", "NSimSun", "Microsoft YaHei"],
        (1, false) => &["Microsoft YaHei", "SimHei", "SimSun"],
        (2, true) => &["MS Mincho", "Yu Mincho", "MS PMincho", "MS Gothic", "Yu Gothic"],
        (2, false) => &["MS Gothic", "Yu Gothic", "Meiryo", "MS PGothic"],
        (3, true) => &["Batang", "Malgun Gothic"],
        _ => &["Malgun Gothic", "Gulim", "Batang"],
    }
}

#[unsafe(no_mangle)]
extern "C" fn kkr_find_cjk_font(_name: *const c_char, ordering: i32, serif: i32, out: *mut kk_font_match) -> i32 {
    let fonts = system_fonts();
    fill_match(cjk_families(ordering, serif != 0).iter().find_map(|f| fonts.find_in_family(f, false, false)), out)
}

/// Families that cover a Unicode script (numbers from `mupdf/ucdn.h`).
fn script_families(script: i32, serif: bool) -> &'static [&'static str] {
    match script {
        // Latin, Greek, Cyrillic, Armenian, Georgian; then also Hebrew and Arabic
        1..=4 | 23 if serif => &["Times New Roman", "Cambria", "Sylfaen", "Segoe UI"],
        1..=6 | 23 => &["Arial", "Segoe UI", "Tahoma", "Sylfaen"],
        // Indic scripts
        9..=18 => &["Nirmala UI", "Mangal"],
        // Thai, Lao, Khmer
        19 | 20 | 30 => &["Leelawadee UI", "Tahoma"],
        21 => &["Microsoft Himalaya"],
        22 => &["Myanmar Text"],
        24 => &["Malgun Gothic"],
        25 => &["Ebrima", "Nyala"],
        // Hiragana, Katakana, Bopomofo, Han
        32..=35 => &["Microsoft YaHei", "Yu Gothic", "MS Gothic", "SimSun", "Malgun Gothic"],
        _ => &["Segoe UI Symbol", "Segoe UI Emoji", "Segoe UI Historic", "Segoe UI"],
    }
}

#[unsafe(no_mangle)]
extern "C" fn kkr_find_fallback_font(
    script: i32,
    _language: i32,
    serif: i32,
    bold: i32,
    italic: i32,
    out: *mut kk_font_match,
) -> i32 {
    let fonts = system_fonts();
    let families = script_families(script, serif != 0);
    fill_match(families.iter().find_map(|f| fonts.find_in_family(f, bold != 0, italic != 0)), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_names_are_split() {
        assert_eq!(split_style("Arial-BoldItalicMT"), ("arial".into(), true, true));
        assert_eq!(split_style("TimesNewRomanPS-BoldMT"), ("timesnewroman".into(), true, false));
        assert_eq!(split_style("TimesNewRomanPSMT"), ("timesnewroman".into(), false, false));
        assert_eq!(split_style("Times New Roman"), ("timesnewroman".into(), false, false));
        assert_eq!(split_style("Calibri,Italic"), ("calibri".into(), false, true));
        assert_eq!(strip_subset_tag("ABCDEF+Arial"), "Arial");
        assert_eq!(strip_subset_tag("A+B"), "A+B");
    }

    #[test]
    fn common_windows_fonts_are_found() {
        let fonts = system_fonts();
        let face = fonts.find("ABCDEF+TimesNewRomanPS-BoldMT", false, false).expect("Times New Roman Bold");
        assert!(face.bold && !face.italic);
        assert_eq!(face.family, "Times New Roman");
        let face = fonts.find("Arial", false, true).expect("Arial Italic");
        assert!(face.italic && !face.bold);
        assert!(fonts.find("NoSuchFontAnywhere", false, false).is_none());
        assert!(fonts.find_similar(false, true, false, false).unwrap().mono);
    }
}
