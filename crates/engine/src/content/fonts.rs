//! Glyphs for typed characters: first from the fonts of the page, then from fonts installed in Windows.
//!
//! An installed font is embedded as a subset with only the glyphs that are used. When more text is typed,
//! the subset grows in place; glyph numbers never change, so earlier text stays valid. The list of embedded
//! glyphs is read back from the document (its /W array), because undo may shrink it behind our back.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::sync::Arc;

use kokodoc_mupdf::sysfont::{Face, system_fonts};
use kokodoc_mupdf::{Document, Error, Font, FontFile, Glyph, Obj, Result};

use super::edit::scope_resources;
use super::model::*;

/// Number of a face in the list of installed fonts.
pub type FaceId = usize;

#[derive(Default)]
pub struct FontBook {
    /// Font object -> character -> glyph. Plain data that stays valid between edits.
    tables: HashMap<i32, Arc<HashMap<char, Glyph>>>,
    files: HashMap<FaceId, Option<Arc<FontFile>>>,
    embedded: HashMap<FaceId, Embedded>,
}

/// An installed font that was embedded during this session.
struct Embedded {
    /// Object number of the composite font, and its name.
    object: i32,
    name: String,
    /// Character of every glyph ever used; may know more glyphs than the document has after an undo.
    chars: HashMap<u32, char>,
}

impl FontBook {
    /// Glyph of an existing font for a character, if the font really contains its shape.
    pub fn page_glyph(&mut self, doc: &Document, page: &PageModel, font: usize, c: char) -> Option<Glyph> {
        let entry = &page.fonts[font];
        let table = match entry.object.and_then(|o| self.tables.get(&o)) {
            Some(table) => table.clone(),
            None => {
                let mut map = HashMap::new();
                for glyph in load_font(doc, page, entry).ok()?.code_table().ok()? {
                    // Only glyphs that stand for exactly one character.
                    if glyph.unicode[1] == 0
                        && let Some(c) = char::from_u32(glyph.unicode[0])
                    {
                        map.entry(c).or_insert(glyph);
                    }
                }
                let table = Arc::new(map);
                // Our own fonts grow while they are used: never remember their contents.
                if let Some(object) = entry.object.filter(|o| self.embedded.values().all(|e| e.object != *o)) {
                    self.tables.insert(object, table.clone());
                }
                table
            }
        };
        let glyph = *same_looking(c).find_map(|c| table.get(&c))?;
        // Characters that occur on the page are certainly there; others may have been dropped when the
        // font was reduced to the used glyphs.
        let used = page.glyphs.iter().any(|g| g.glyph.cid == glyph.cid && page.shows[g.show].state.font == Some(font));
        let exists = used || c.is_whitespace() || load_font(doc, page, entry).ok()?.has_shape(glyph.cid);
        exists.then_some(glyph)
    }

    fn file(&mut self, face: FaceId) -> Option<Arc<FontFile>> {
        self.files
            .entry(face)
            .or_insert_with(|| {
                let f = system_fonts().faces().get(face)?;
                FontFile::open(&f.path, f.index).ok().map(Arc::new)
            })
            .clone()
    }

    /// Glyph number and width of a character in an installed font.
    pub fn face_glyph(&mut self, face: FaceId, c: char) -> Option<(u32, f32)> {
        let file = self.file(face)?;
        same_looking(c).find_map(|c| file.glyph(c))
    }

    /// Ascender and descender of an installed font as fractions of the font size.
    pub fn face_metrics(&mut self, face: FaceId) -> (f32, f32) {
        self.file(face).and_then(|f| f.info().ok()).map_or((0.8, -0.2), |i| (i.ascent, i.descent))
    }

    /// The installed font closest to an existing one that has the character.
    pub fn similar_face(&mut self, entry: &FontEntry, c: char) -> Option<FaceId> {
        let fonts = system_fonts();
        let info = &entry.info;
        let candidates = [
            fonts.find(&entry.base_font, info.bold, info.italic),
            fonts.find(&info.name, info.bold, info.italic),
            fonts.find_similar(looks_serif(entry), info.mono, info.bold, info.italic),
        ];
        let candidates: Vec<FaceId> = candidates.into_iter().flatten().filter(|f| f.embeddable).map(face_id).collect();
        candidates
            .into_iter()
            .find(|&id| self.face_glyph(id, c).is_some())
            .or_else(|| self.fallback_face(info.bold, info.italic, c))
    }

    /// Any common installed font that has the character.
    pub fn fallback_face(&mut self, bold: bool, italic: bool, c: char) -> Option<FaceId> {
        let families = ["Arial", "Segoe UI", "Segoe UI Symbol", "Microsoft YaHei", "Malgun Gothic", "Segoe UI Emoji"];
        families
            .iter()
            .filter_map(|f| system_fonts().find_in_family(f, bold, italic))
            .map(face_id)
            .find(|&id| self.face_glyph(id, c).is_some())
    }

    /// Makes sure the document contains an installed font with the given glyphs (glyph number and
    /// character) and returns the font object. Must run inside an undo operation.
    pub fn embed<'d>(&mut self, doc: &'d Document, face: FaceId, glyphs: &[(u32, char)]) -> Result<Obj<'d>> {
        let file = self.file(face).ok_or_else(|| Error::new("cannot read the font file"))?;
        // An undone edit may have taken the font with it.
        let existing = match self.embedded.get(&face) {
            Some(e) => {
                let is_ours = |f: &Obj| f.get("BaseFont").and_then(|n| n.as_name()).is_some_and(|n| n == e.name);
                Some(doc.object(e.object)?).filter(|f| f.get("DescendantFonts").is_some() && is_ours(f))
            }
            None => None,
        };
        let font = match existing {
            Some(font) => font,
            None => {
                let font = new_font(doc, &system_fonts().faces()[face], &file)?;
                let object = font.number().unwrap_or(0);
                let name = font.get("BaseFont").and_then(|n| n.as_name()).unwrap_or_default();
                let chars = self.embedded.remove(&face).map(|e| e.chars).unwrap_or_default();
                self.embedded.insert(face, Embedded { object, name, chars });
                font
            }
        };
        let entry = self.embedded.get_mut(&face).expect("registered above");
        for &(gid, c) in glyphs {
            entry.chars.entry(gid).or_insert(c);
        }

        let descendants = font.get("DescendantFonts").ok_or_else(|| Error::new("damaged font"))?;
        let descendant = descendants.at(0).ok_or_else(|| Error::new("damaged font"))?;
        let present = embedded_glyphs(&descendant);
        let wanted: BTreeSet<u32> = present.iter().copied().chain(glyphs.iter().map(|g| g.0)).collect();
        if wanted.len() == present.len() {
            return Ok(font);
        }

        let widths = doc.new_array()?;
        for &gid in &wanted {
            widths.push(&doc.new_int(i64::from(gid))?)?;
            let width = doc.new_array()?;
            width.push(&doc.new_real((file.advance(gid) * 1000.0 * 8.0).round() / 8.0)?)?;
            widths.push(&width)?;
        }
        descendant.set("W", &widths)?;

        let data = file.subset(&wanted)?;
        let descriptor = descendant.get("FontDescriptor").ok_or_else(|| Error::new("damaged font"))?;
        let program = descriptor.get("FontFile2").or_else(|| descriptor.get("FontFile3"));
        let program = program.ok_or_else(|| Error::new("damaged font"))?;
        doc.update_stream(&program, &data, false)?;
        if descriptor.get("FontFile2").is_some() {
            program.set("Length1", &doc.new_int(data.len() as i64)?)?;
        }

        let chars = wanted.iter().filter_map(|g| Some((*g, *entry.chars.get(g)?)));
        let to_unicode = font.get("ToUnicode").ok_or_else(|| Error::new("damaged font"))?;
        doc.update_stream(&to_unicode, to_unicode_map(chars).as_bytes(), false)?;
        // MuPDF keeps loaded fonts until their object changes, now and whenever this step is undone or redone.
        // Without this "change" new letters would stay invisible.
        font.set("DescendantFonts", &descendants)?;
        Ok(font)
    }
}

/// Loads a font of the page.
fn load_font<'d>(doc: &'d Document, page: &PageModel, entry: &FontEntry) -> Result<Font<'d>> {
    let (scope, name) = &entry.found;
    let resources = scope_resources(doc, page, *scope)?;
    let dict = match entry.object {
        Some(object) => doc.object(object)?,
        None => {
            let fonts = resources.get("Font");
            fonts.and_then(|f| f.get(name)).ok_or_else(|| Error::new("font is missing"))?
        }
    };
    doc.load_font(&dict, Some(&resources))
}

/// Whether a font has serifs. The flag in the file is often wrong, so well-known names come first.
fn looks_serif(entry: &FontEntry) -> bool {
    const SANS: &[&str] = &[
        "sans",
        "arial",
        "helvet",
        "calibri",
        "ubuntu",
        "verdana",
        "tahoma",
        "roboto",
        "segoe",
        "trebuchet",
        "futura",
        "gothic",
        "grotes",
        "myriad",
        "frutiger",
        "univers",
        "lato",
        "inter",
        "candara",
        "corbel",
        "bahnschrift",
    ];
    const SERIF: &[&str] = &[
        "times",
        "serif",
        "georgia",
        "garamond",
        "cambria",
        "minion",
        "palatino",
        "bookman",
        "schoolbook",
        "roman",
        "constantia",
        "caslon",
        "baskerville",
        "bodoni",
        "didot",
        "academy",
        "petersburg",
        "journal",
        "cmr",
        "lmroman",
    ];
    let name = entry.base_font.to_lowercase();
    let mentions = |list: &[&str]| list.iter().any(|w| name.contains(w));
    // "Sans" wins over "serif": think of "MS Sans Serif".
    if mentions(SANS) { false } else { mentions(SERIF) || entry.info.serif }
}

/// Number of a face returned by the index of installed fonts.
pub fn face_id(face: &Face) -> FaceId {
    let faces = system_fonts().faces();
    (face as *const Face as usize - faces.as_ptr() as usize) / size_of::<Face>()
}

/// The character itself, then characters drawn the same way that fonts may offer instead.
fn same_looking(c: char) -> impl Iterator<Item = char> {
    let others: &[char] = match c {
        '-' => &['\u{2010}', '\u{2011}', '\u{ad}'],
        '\u{2010}' | '\u{2011}' | '\u{ad}' => &['-'],
        ' ' => &['\u{a0}'],
        '\u{a0}' => &[' '],
        '\u{2126}' => &['Ω'],
        '\u{b5}' => &['μ'],
        'μ' => &['\u{b5}'],
        _ => &[],
    };
    std::iter::once(c).chain(others.iter().copied())
}

/// Composite font without glyphs; [`FontBook::embed`] fills it.
fn new_font<'d>(doc: &'d Document, face: &Face, file: &FontFile) -> Result<Obj<'d>> {
    let info = file.info()?;
    let name = format!("{}+{}", subset_tag(&face.postscript_name), info.postscript_name);
    let name = doc.new_name(&name)?;
    let int = |v: f32| doc.new_int(v.round() as i64);

    let descriptor = doc.new_dict()?;
    descriptor.set("Type", &doc.new_name("FontDescriptor")?)?;
    descriptor.set("FontName", &name)?;
    let symbolic = 4;
    let flags = symbolic + i64::from(face.mono) + 2 * i64::from(face.serif) + 64 * i64::from(face.italic);
    descriptor.set("Flags", &doc.new_int(flags)?)?;
    let bbox = doc.new_array()?;
    for v in [info.bbox.x0, info.bbox.y0, info.bbox.x1, info.bbox.y1] {
        bbox.push(&int(v * 1000.0)?)?;
    }
    descriptor.set("FontBBox", &bbox)?;
    descriptor.set("ItalicAngle", &int(if face.italic { -12.0 } else { 0.0 })?)?;
    descriptor.set("Ascent", &int(info.ascent * 1000.0)?)?;
    descriptor.set("Descent", &int(info.descent * 1000.0)?)?;
    descriptor.set("CapHeight", &int(info.ascent * 750.0)?)?;
    descriptor.set("StemV", &int(if face.bold { 140.0 } else { 80.0 })?)?;
    let program_dict = doc.new_dict()?;
    if info.cff {
        program_dict.set("Subtype", &doc.new_name("OpenType")?)?;
    }
    let program = doc.add_stream(b"", Some(&program_dict), false)?;
    descriptor.set(if info.cff { "FontFile3" } else { "FontFile2" }, &program)?;

    let descendant = doc.new_dict()?;
    descendant.set("Type", &doc.new_name("Font")?)?;
    descendant.set("Subtype", &doc.new_name(if info.cff { "CIDFontType0" } else { "CIDFontType2" })?)?;
    descendant.set("BaseFont", &name)?;
    let system = doc.new_dict()?;
    system.set("Registry", &doc.new_string(b"Adobe")?)?;
    system.set("Ordering", &doc.new_string(b"Identity")?)?;
    system.set("Supplement", &doc.new_int(0)?)?;
    descendant.set("CIDSystemInfo", &system)?;
    if !info.cff {
        descendant.set("CIDToGIDMap", &doc.new_name("Identity")?)?;
    }
    descendant.set("FontDescriptor", &doc.add_object(&descriptor)?)?;

    let font = doc.new_dict()?;
    font.set("Type", &doc.new_name("Font")?)?;
    font.set("Subtype", &doc.new_name("Type0")?)?;
    font.set("BaseFont", &name)?;
    font.set("Encoding", &doc.new_name("Identity-H")?)?;
    font.set("ToUnicode", &doc.add_stream(b"", None, false)?)?;
    let descendants = doc.new_array()?;
    descendants.push(&doc.add_object(&descendant)?)?;
    font.set("DescendantFonts", &descendants)?;
    doc.add_object(&font)
}

/// Six capital letters that mark a font as a subset, derived from its name.
fn subset_tag(name: &str) -> String {
    let mut hash = name.bytes().fold(14695981039346656037u64, |h, b| (h ^ u64::from(b)).wrapping_mul(1099511628211));
    (0..6)
        .map(|_| {
            let letter = (hash % 26) as u8;
            hash /= 26;
            char::from(b'A' + letter)
        })
        .collect()
}

/// Glyph numbers listed in the /W array written by [`FontBook::embed`].
fn embedded_glyphs(descendant: &Obj) -> BTreeSet<u32> {
    let Some(widths) = descendant.get("W") else { return BTreeSet::new() };
    widths.items().iter().step_by(2).filter_map(|o| o.as_int()).map(|g| g as u32).collect()
}

fn to_unicode_map(chars: impl Iterator<Item = (u32, char)>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let chars: Vec<(u32, char)> = chars.collect();
    for block in chars.chunks(100) {
        let _ = writeln!(out, "{} beginbfchar", block.len());
        for (gid, c) in block {
            let _ = write!(out, "<{gid:04X}> <");
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "{unit:04X}");
            }
            out.push_str(">\n");
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_tags_have_six_capitals() {
        let tag = subset_tag("TimesNewRomanPSMT");
        assert!(tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()));
        assert_ne!(tag, subset_tag("ArialMT"));
    }

    #[test]
    fn embedded_font_grows_and_survives_undo() {
        let doc = Document::create().unwrap();
        doc.enable_journal().unwrap();
        let face = face_id(system_fonts().find_in_family("Arial", false, false).unwrap());
        let mut book = FontBook::default();
        let glyph = |book: &mut FontBook, c: char| (book.face_glyph(face, c).unwrap().0, c);
        let text = |doc: &Document, object: i32, gids: &[u32]| -> String {
            let font = doc.load_font(&doc.object(object).unwrap(), None).unwrap();
            let codes: Vec<u8> = gids.iter().flat_map(|g| (*g as u16).to_be_bytes()).collect();
            let glyphs = font.decode(&codes).unwrap();
            assert!(glyphs.iter().all(|g| font.has_shape(g.cid)), "every glyph has its shape");
            glyphs.iter().flat_map(|g| g.text().collect::<Vec<_>>()).collect()
        };

        let (a, b) = (glyph(&mut book, 'Ж'), glyph(&mut book, '-'));
        let object = doc.operation("one", |d| Ok(book.embed(d, face, &[a])?.number().unwrap())).unwrap();
        assert_eq!(text(&doc, object, &[a.0]), "Ж");
        doc.operation("two", |d| book.embed(d, face, &[a, b]).map(drop)).unwrap();
        assert_eq!(text(&doc, object, &[a.0, b.0]), "Ж-", "a font that is in use grows");

        doc.undo().unwrap();
        assert_eq!(text(&doc, object, &[a.0]), "Ж");
        doc.redo().unwrap();
        assert_eq!(text(&doc, object, &[a.0, b.0]), "Ж-");
        doc.undo().unwrap();

        // What was loaded during an operation that is taken back does not count any more.
        let operation = doc.begin_operation("a version that nobody wanted").unwrap();
        book.embed(&doc, face, &[b]).unwrap();
        assert_eq!(text(&doc, object, &[a.0, b.0]), "Ж-");
        drop(operation);
        let font = doc.load_font(&doc.object(object).unwrap(), None).unwrap();
        assert!(font.has_shape(a.0) && !font.has_shape(b.0));
        drop(font);
        doc.operation("again", |d| book.embed(d, face, &[b]).map(drop)).unwrap();
        assert_eq!(text(&doc, object, &[a.0, b.0]), "Ж-", "the glyph lost by undo is added again");

        let font = doc.object(object).unwrap().get("DescendantFonts").unwrap().at(0).unwrap();
        let program = font.get("FontDescriptor").unwrap().get("FontFile2").unwrap();
        let size = program.stream().unwrap().len();
        assert!(size < 120_000, "only used glyphs are stored, got {size} bytes");
    }
}
