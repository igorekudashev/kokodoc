//! Random chains of everything that a user can do with a document:
//! `stress [--rounds N] [--steps N] [--seed N] [--with FILE]... [--keep FOLDER] FILE...`
//!
//! A page key stands for one appearance of a page. Whatever happens (changes, undoing, saving, inserting other
//! files), a page with a known key has to look as it did when it was seen for the first time: on screen and in
//! every file that is written. `--with` are files whose pages get inserted; `--keep` collects the last file of
//! every run for other programs to look at.

mod shared;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kokodoc_engine::attachments::FileChoice;
use kokodoc_engine::content::Align;
use kokodoc_engine::content::fonts::face_id;
use kokodoc_engine::forms::{FieldKind, FieldValue};
use kokodoc_engine::images::PictureSource;
use kokodoc_engine::objects::{EditChar, Grouping, LineId, PageObjects, Shape, TextEdit, TextTarget};
use kokodoc_engine::pages::{PageEntry, PageId, PageKey};
use kokodoc_engine::pdf::{Document, LIST_ANNOTS, LIST_WIDGETS, Matrix, Point};
use kokodoc_engine::render::{Renderer, TileId};
use kokodoc_engine::search::Query;
use kokodoc_engine::session::{Notice, Phase, Session, unsaved};
use kokodoc_mupdf::sysfont::system_fonts;
use shared::{Random, jobs, read, report, run_all, run_apart, settle, wait};

/// The longer side of the pictures that are compared.
const SIDE: f32 = 260.0;
/// Pages looked at after one step, and pages of one document.
const NEW_PAGES: usize = 12;
const PASSWORD: &str = "123";

const WORDS: &[&str] =
    &["слово", "a", " ", "Ещё раз, ", "\n", "№ 5", "fi", "ё", "длинноесловобезпробелов", "漢字", "—", "Temperatur"];

/// How a page looks when it is drawn small.
struct Look {
    size: [usize; 2],
    rgba: Vec<u8>,
}

impl Look {
    /// Scale and size in pixels for a page.
    fn measure(width: f32, height: f32) -> (f32, [usize; 2]) {
        let scale = SIDE / width.max(height);
        (scale, [width, height].map(|s| (s * scale).ceil().max(1.0) as usize))
    }

    fn of(doc: &Document, index: usize) -> Result<Self, String> {
        let error = |e: kokodoc_engine::pdf::Error| e.message;
        let info = doc.page_info(index).map_err(error)?;
        let (scale, size) = Self::measure(info.width, info.height);
        let list = doc.page_list(index, LIST_ANNOTS | LIST_WIDGETS, None).map_err(error)?;
        let mut rgba = vec![0u8; size[0] * size[1] * 4];
        list.render(&Matrix::scale(scale, scale), 0, 0, size[0], size[1], &mut rgba, None).map_err(error)?;
        Ok(Self { size, rgba })
    }

    /// Describes the difference to another picture of the same page.
    fn difference(&self, other: &Self) -> Option<String> {
        if self.size != other.size {
            return Some(format!("the size is {:?} instead of {:?}", other.size, self.size));
        }
        let pixels = self.rgba.chunks(4).zip(other.rgba.chunks(4));
        let differ: Vec<u8> = pixels.map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap()).collect();
        // Numbers are rounded when they are written, and pictures are scaled from whatever size is in the cache:
        // edges may look a little different.
        let count = |limit: u8| differ.iter().filter(|d| **d > limit).count();
        let (a_little, a_lot) = (count(16), count(64));
        (a_lot > 0 || a_little > 400).then(|| format!("{a_little} pixels differ, {a_lot} of them a lot"))
    }

    /// Keeps the picture for a closer look.
    fn write(&self, file: &Path) {
        let rgb = self.rgba.chunks(4).flat_map(|p| [p[0], p[1], p[2]]);
        let mut data = format!("P6 {} {} 255\n", self.size[0], self.size[1]).into_bytes();
        data.extend(rgb);
        let _ = std::fs::write(file, data);
    }
}

struct Run {
    random: Random,
    session: Session,
    renderer: Renderer,
    looks: HashMap<PageKey, Look>,
    /// Files whose pages can be inserted.
    others: Vec<PathBuf>,
    folder: PathBuf,
    /// What has been done so far.
    log: Vec<String>,
    files: usize,
    checks: usize,
}

type Outcome = Result<(), String>;

impl Run {
    fn note(&mut self, text: impl Into<String>) {
        self.log.push(text.into());
    }

    fn entries(&self) -> Vec<PageEntry> {
        self.session.status().pages.entries.clone()
    }

    fn keys(&self) -> Vec<PageKey> {
        self.entries().iter().map(|e| e.key).collect()
    }

    fn some_page(&mut self) -> PageEntry {
        let entries = self.entries();
        entries[self.random.next(entries.len())]
    }

    fn some_pages(&mut self, most: usize) -> Vec<PageId> {
        let entries = self.entries();
        let count = 1 + self.random.next(most);
        let mut pages: Vec<PageId> = (0..count).map(|_| entries[self.random.next(entries.len())].id).collect();
        pages.sort();
        pages.dedup();
        pages
    }

    fn new_file(&mut self, name: &str) -> PathBuf {
        self.files += 1;
        self.folder.join(format!("{name}-{}.pdf", self.files))
    }

    /// Waits for the end of a step and looks at the pages that are new or different.
    fn finish_step(&mut self) -> Outcome {
        settle(&self.session)?;
        for notice in self.session.take_notices() {
            if let Notice::Failed(action, reason) = notice {
                let expected = ["at least one page has to remain", "the attached file is missing"];
                if !expected.iter().any(|e| reason.contains(e)) {
                    return Err(format!("{action:?} failed: {reason}"));
                }
                self.note(format!("({action:?} refused: {reason})"));
            }
        }
        let entries = self.entries();
        let mut keys: Vec<PageKey> = entries.iter().map(|e| e.key).collect();
        let mut ids: Vec<PageId> = entries.iter().map(|e| e.id).collect();
        keys.sort();
        ids.sort();
        if entries.is_empty() || keys.windows(2).any(|k| k[0] == k[1]) || ids.windows(2).any(|i| i[0] == i[1]) {
            return Err("pages are missing or appear twice".into());
        }
        let new: Vec<PageEntry> = entries.into_iter().filter(|e| !self.looks.contains_key(&e.key)).collect();
        for entry in new.into_iter().take(NEW_PAGES) {
            let look = self.draw(&entry)?;
            self.looks.insert(entry.key, look);
        }
        Ok(())
    }

    /// Draws a page in the way the window does.
    fn draw(&self, entry: &PageEntry) -> Result<Look, String> {
        let (scale, size) = Look::measure(entry.width, entry.height);
        let id = TileId::new(entry.key, scale, 0, 0, size[0] as u32, size[1] as u32);
        self.renderer.set_wanted(self.session.shared(), vec![id]);
        let rgba = read("drawing a page", || {
            let found = self.renderer.take_results().into_iter().find(|t| t.id == id).map(|t| Ok(t.rgba));
            found.or_else(|| self.renderer.failure(entry.key).map(Err))
        })?;
        Ok(Look { size, rgba: rgba.map_err(|e| format!("a page cannot be drawn: {e}"))? })
    }

    /// Compares what is in a file with what was seen on screen.
    fn check_file(&mut self, file: &Path, pages: &[PageKey]) -> Outcome {
        self.checks += 1;
        let doc = Document::open(file).map_err(|e| format!("a written file does not open: {}", e.message))?;
        if doc.needs_password() && !doc.authenticate(PASSWORD).unwrap_or(false) {
            return Err("a written file has another password".into());
        }
        let count = doc.page_count().map_err(|e| e.message)?;
        if count != pages.len() {
            return Err(format!("a written file has {count} pages instead of {}", pages.len()));
        }
        for (index, key) in pages.iter().enumerate() {
            let Some(known) = self.looks.get(key) else { continue };
            let found = Look::of(&doc, index)?;
            if let Some(difference) = known.difference(&found) {
                known.write(&self.folder.join("expected.ppm"));
                found.write(&self.folder.join("found.ppm"));
                return Err(format!("page {} of {} looks different: {difference}", index + 1, file.display()));
            }
        }
        if doc.info().map_err(|e| e.message)?.was_repaired {
            return Err("a written file is damaged".into());
        }
        Ok(())
    }

    /// Compares the document in memory, and pages on screen, with what was seen before.
    fn check(&mut self) -> Outcome {
        let keys = self.keys();
        let status = self.session.status();
        if status.modified {
            let copy = self.new_file("copy");
            let document = unsaved().pop().ok_or("the document is not among the unsaved ones")?;
            document.write_copy(&copy, Duration::from_secs(20)).map_err(|e| format!("no copy: {}", e.message))?;
            // Writing the copy ends what is being typed.
            let keys = self.keys();
            self.check_file(&copy, &keys)?;
            let _ = std::fs::remove_file(copy);
        } else if let Some(path) = status.path.filter(|_| !status.needs_name) {
            self.check_file(&path, &keys)?;
        }
        // Nothing may come from the cache.
        self.renderer.forget_document(self.session.id());
        for entry in self.entries() {
            if self.looks.contains_key(&entry.key) && self.random.next(3) == 0 {
                let found = self.draw(&entry)?;
                if let Some(difference) = self.looks[&entry.key].difference(&found) {
                    self.looks[&entry.key].write(&self.folder.join("expected.ppm"));
                    found.write(&self.folder.join("found.ppm"));
                    return Err(format!("a page on screen looks different from before: {difference}"));
                }
            }
        }
        Ok(())
    }

    // ---- what a user can do ----

    /// What can be edited on some page. When nobody waits for the document, the page may change or disappear
    /// in the meantime.
    fn objects(&mut self, grouping: Grouping) -> Result<Option<(PageEntry, Arc<PageObjects>)>, String> {
        let page = self.some_page().id;
        read("reading a page", || {
            let Some(entry) = self.entries().into_iter().find(|e| e.id == page) else { return Some(None) };
            self.session.page_objects(entry.key, grouping).map(|objects| Some((entry, objects)))
        })
    }

    fn edit_text(&mut self, leave_open: bool) -> Outcome {
        let grouping = if self.random.next(2) == 0 { Grouping::Paragraphs } else { Grouping::Lines };
        let Some((entry, objects)) = self.objects(grouping)? else { return Ok(()) };
        let is_new = objects.texts.is_empty() || self.random.next(5) == 0;
        let (target, mut chars, mut shape) = if is_new {
            let at = Point::new(self.random.real(10.0, entry.width), self.random.real(10.0, entry.height));
            let shape = Shape { offset: at, align: Align::Left, left: 0.0, right: 0.0, wraps: false, pitch: 0.0 };
            (TextTarget::New { at }, Vec::new(), Shape { offset: Point::new(0.0, 0.0), ..shape })
        } else {
            let index = self.random.next(objects.texts.len());
            // Include partial paragraphs and separately detected lines in the same save/undo checks.
            let manual = if self.random.next(4) == 0 {
                let row = |text, line| LineId { text, line };
                let second = if objects.texts[index].lines.len() > 1 { row(index, 1) } else { row(index + 1, 0) };
                objects.join_lines(entry.key, &[second, row(index, 0)]).ok()
            } else {
                None
            };
            let (target, text) = match manual {
                Some((target, ref text)) => (target, text),
                None => (TextTarget::Existing { key: entry.key, grouping, index }, &objects.texts[index]),
            };
            let char = |(i, &c)| EditChar { c, keep: Some(i), like: Some(i), face: None, size: None, color: None };
            let chars = text.chars.iter().enumerate().map(char).collect::<Vec<EditChar>>();
            (target, chars, text.shape)
        };
        let versions = 1 + self.random.next(4);
        let before = self.entries();
        for number in 1..=versions {
            let at = self.random.next(chars.len() + 1);
            match self.random.next(6) {
                0 if !chars.is_empty() => {
                    let end = (at + 1 + self.random.next(12)).min(chars.len());
                    drop(chars.drain(at.min(end)..end));
                }
                1 => shape.offset = Point::new(self.random.real(-40.0, 40.0), self.random.real(-40.0, 40.0)),
                2 => chars.iter_mut().skip(at).take(5).for_each(|c| c.color = Some([200, 0, 80])),
                3 => {
                    let size = self.random.real(5.0, 30.0);
                    chars.iter_mut().skip(at).take(8).for_each(|c| c.size = Some(size));
                }
                _ => {
                    let like = chars.get(at).or(chars.last()).and_then(|c| c.like);
                    let word = WORDS[self.random.next(WORDS.len())];
                    // New text has nothing to imitate.
                    let arial = || system_fonts().find("Arial", false, false).map(face_id);
                    let (face, size) = if like.is_none() { (arial(), Some(12.0)) } else { (None, None) };
                    let new = |c| EditChar { c, keep: None, like, face, size, color: size.map(|_| [0; 3]) };
                    chars.splice(at..at, word.chars().map(new));
                }
            }
            let edit = TextEdit { page: entry.id, target: target.clone(), chars: chars.clone(), shape };
            self.session.draft_text(edit, number as u64);
            if self.random.next(2) == 0 {
                std::thread::sleep(Duration::from_millis(self.random.next(4) as u64));
            }
        }
        let keep = self.random.next(5) > 0;
        let joined = matches!(target, TextTarget::Lines { .. });
        self.note(format!(
            "text: new {is_new}, joined {joined}, {versions} versions, kept {keep}, left open {leave_open}"
        ));
        if leave_open {
            return Ok(());
        }
        self.session.finish_draft(keep);
        settle(&self.session)?;
        let after = self.entries();
        // Finishing an older draft can give its page another key.
        let changed = |(a, b): &(&PageEntry, &PageEntry)| a.key != b.key && a.layers.is_none();
        let changed: Vec<PageId> = before.iter().zip(&after).filter(changed).map(|(a, _)| a.id).collect();
        if before.len() != after.len() || changed.iter().any(|id| *id != entry.id) || !keep && !changed.is_empty() {
            return Err("typing has changed other pages".into());
        }
        Ok(())
    }

    fn change_picture(&mut self) -> Outcome {
        let Some((entry, objects)) = self.objects(Grouping::Paragraphs)? else { return Ok(()) };
        let source = |random: &mut Random| {
            let (width, height) = (1 + random.next(40) as u32, 1 + random.next(40) as u32);
            // One color: noise would look different whenever it is scaled in another way.
            let color = [0; 3].map(|_| random.next(256) as u8);
            let rgba = (0..width * height).flat_map(|_| [color[0], color[1], color[2], 255]).collect();
            PictureSource::Pixels { width, height, rgba: Arc::new(rgba) }
        };
        let what = if objects.pictures.is_empty() { 0 } else { self.random.next(6) };
        let picture = self.random.next(objects.pictures.len());
        match what {
            0 | 1 => {
                let at = Point::new(self.random.real(0.0, entry.width), self.random.real(0.0, entry.height));
                let source = source(&mut self.random);
                self.session.add_picture(entry.id, source, (what == 0).then_some(at));
            }
            2 => {
                let source = source(&mut self.random);
                self.session.replace_picture(entry.id, entry.key, picture, source);
            }
            3 => self.session.remove_picture(entry.id, entry.key, picture),
            _ => {
                let mut matrix = objects.pictures[picture].matrix;
                for number in 0..1 + self.random.next(4) {
                    let (zoom, x, y) =
                        (self.random.real(0.7, 1.3), self.random.real(-30.0, 30.0), self.random.real(-30.0, 30.0));
                    matrix = matrix.then(&Matrix::scale(zoom, zoom)).then(&Matrix::translate(x, y));
                    self.session.draft_picture(entry.id, entry.key, picture, matrix, number as u64);
                }
                self.session.finish_draft(self.random.next(4) > 0);
            }
        }
        self.note(format!("picture: {}", ["added", "added", "replaced", "removed", "moved", "moved"][what]));
        Ok(())
    }

    fn change_pages(&mut self) -> Outcome {
        let before: Vec<PageId> = self.entries().iter().map(|e| e.id).collect();
        let keys = self.keys();
        let chosen = self.some_pages(5);
        let is_chosen = |id: &PageId| chosen.contains(id);
        let target = (self.random.next(4) > 0).then_some(before[self.random.next(before.len())]);
        let what = self.random.next(3);
        let expected: Vec<PageId> = match what {
            0 => {
                self.session.delete_pages(chosen.clone());
                let rest: Vec<PageId> = before.iter().filter(|id| !is_chosen(id)).copied().collect();
                if rest.is_empty() { before.clone() } else { rest }
            }
            1 => {
                self.session.move_pages(chosen.clone(), target);
                // In front of the first page after the target that stays where it is.
                let at = target.map_or(before.len(), |t| before.iter().position(|id| *id == t).unwrap());
                let (first, last) = before.split_at(at);
                let stay = |part: &[PageId]| part.iter().filter(|id| !is_chosen(id)).copied().collect::<Vec<_>>();
                let moved = before.iter().filter(|id| is_chosen(id)).copied().collect();
                [stay(first), moved, stay(last)].concat()
            }
            _ => {
                self.session.rotate_pages(chosen.clone(), 1 + self.random.next(3) as i32);
                before.clone()
            }
        };
        self.note(format!("pages: {} {}", ["delete", "move", "turn"][what], chosen.len()));
        settle(&self.session)?;
        let after: Vec<PageId> = self.entries().iter().map(|e| e.id).collect();
        if after != expected {
            return Err("the pages are in another order than expected".into());
        }
        let turned = self.keys().iter().zip(&keys).filter(|(a, b)| a != b).count();
        if what == 2 && turned != chosen.len() {
            return Err(format!("{turned} pages were turned instead of {}", chosen.len()));
        }
        Ok(())
    }

    fn insert(&mut self) -> Outcome {
        let target = (self.random.next(3) > 0).then_some(self.some_page().id);
        if self.others.is_empty() || self.random.next(4) == 0 {
            self.session.insert_blank(target);
            self.note("an empty page");
            return Ok(());
        }
        let count = 1 + self.random.next(2);
        let files: Vec<PathBuf> =
            (0..count).map(|_| self.others[self.random.next(self.others.len())].clone()).collect();
        self.note(format!("insert {files:?}"));
        self.session.insert_files(files, target);
        Ok(())
    }

    fn fill(&mut self) -> Outcome {
        let entry = self.some_page();
        let session = &self.session;
        let details = read("details", || session.page_details(entry.key))?;
        let fields: Vec<_> = details.fields.iter().filter(|f| !f.read_only).collect();
        if fields.is_empty() {
            return self.attach();
        }
        let field = fields[self.random.next(fields.len())];
        let value = match &field.kind {
            FieldKind::Text { .. } => FieldValue::Text(WORDS[self.random.next(WORDS.len())].into()),
            FieldKind::Choice { options, .. } => FieldValue::Options(vec![self.random.next(options.len())]),
            _ => FieldValue::Toggle,
        };
        self.session.fill_field(entry.id, field.index, value);
        self.note("a field");
        Ok(())
    }

    fn attach(&mut self) -> Outcome {
        let files = self.session.status().files;
        if !files.is_empty() && self.random.next(2) == 0 {
            let file = &files[self.random.next(files.len())];
            if self.random.next(2) == 0 {
                let target = self.folder.join("attached");
                self.session.save_file(FileChoice::Listed(file.key.clone()), &target);
                self.note("write an attached file");
            } else {
                self.session.detach_file(file.key.clone());
                self.note("detach a file");
            }
        } else {
            let file = self.folder.join(format!("приложение {}.txt", self.random.next(3)));
            std::fs::write(&file, vec![b'x'; self.random.next(5000)]).map_err(|e| e.to_string())?;
            self.session.attach_files(vec![file]);
            self.note("attach a file");
        }
        Ok(())
    }

    /// Some steps back or forward.
    fn travel(&mut self) -> Outcome {
        let count = 1 + self.random.next(4);
        let back = self.random.next(3) > 0;
        (0..count).for_each(|_| if back { self.session.undo() } else { self.session.redo() });
        self.note(format!("{count} times {}", if back { "undo" } else { "redo" }));
        Ok(())
    }

    /// Back to the beginning and forward again.
    fn travel_far(&mut self) -> Outcome {
        // A layered draft has a temporary key. Freeze it as a history step before counting undos,
        // even when the previous operation left the draft open on a page with no earlier history.
        self.session.finish_draft(true);
        self.finish_step()?;
        let keys = self.keys();
        let mut count = 0;
        while self.session.status().undo.is_some() && count < 40 {
            self.session.undo();
            settle(&self.session)?;
            count += 1;
        }
        self.note(format!("{count} steps back and forward"));
        self.finish_step()?;
        self.check()?;
        (0..count).for_each(|_| self.session.redo());
        self.finish_step()?;
        if self.keys() != keys {
            return Err("undoing and redoing everything leads to another document".into());
        }
        self.check()
    }

    fn save(&mut self) -> Outcome {
        let status = self.session.status();
        let what = self.random.next(4);
        if what == 0 {
            let chosen = self.some_pages(6);
            let target = self.new_file("extracted");
            self.session.extract(chosen.clone(), &target);
            self.note(format!("extract {} pages", chosen.len()));
            self.finish_step()?;
            let entries = self.entries();
            let keys: Vec<PageKey> = entries.iter().filter(|e| chosen.contains(&e.id)).map(|e| e.key).collect();
            return self.check_file(&target, &keys);
        }
        let as_new = status.needs_name || what == 1;
        if as_new {
            // Sometimes in the place of the present file.
            let same = status.path.filter(|_| !status.needs_name && self.random.next(2) == 0);
            let target = same.unwrap_or_else(|| self.new_file("saved"));
            self.session.save_as(&target);
            self.note("save as");
        } else {
            self.session.save();
            self.note("save");
        }
        self.finish_step()?;
        let status = self.session.status();
        if status.modified {
            return Err("the document is still modified after saving".into());
        }
        let keys = self.keys();
        self.check_file(&status.path.ok_or("a saved document has a path")?, &keys)
    }

    /// Several things at once, without waiting for any of them.
    fn hurry(&mut self) -> Outcome {
        self.note("in a hurry:");
        for _ in 0..3 + self.random.next(5) {
            let page = self.some_page();
            let what = self.random.next(8);
            match what {
                0 => self.session.undo(),
                1 => self.session.redo(),
                2 => self.session.rotate_pages(vec![page.id], 1),
                3 => self.session.delete_pages(vec![page.id]),
                4 => self.session.insert_blank(Some(page.id)),
                5 => drop(self.session.search(Query::new("the").unwrap(), 0)),
                6 => self.change_picture()?,
                _ => self.edit_text(true)?,
            }
            if let Some(name) = ["undo", "redo", "turn", "delete", "empty page", "search"].get(what) {
                self.note(format!("- {name}"));
            }
        }
        Ok(())
    }

    fn step(&mut self) -> Outcome {
        match self.random.next(20) {
            0..=5 => self.edit_text(false)?,
            6 => self.edit_text(true)?,
            7 | 8 => self.change_picture()?,
            9 | 10 => self.change_pages()?,
            11 => self.insert()?,
            12 | 13 => self.fill()?,
            14 | 15 => self.travel()?,
            16 => self.travel_far()?,
            17 | 18 => self.save()?,
            _ => self.hurry()?,
        }
        self.finish_step()?;
        if self.random.next(4) == 0 { self.check() } else { Ok(()) }
    }
}

/// Works with a copy of a file; the result tells how many files were compared.
pub fn use_file(
    file: &Path,
    seed: u64,
    steps: usize,
    others: Vec<PathBuf>,
    keep: Option<&Path>,
) -> Result<String, String> {
    let folder = std::env::temp_dir().join("kokodoc-stress").join(format!("{seed:016x}"));
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let copy = folder.join("original.pdf");
    std::fs::copy(file, &copy).map_err(|e| e.to_string())?;
    let renderer = Renderer::new(|| {});
    // Some documents are new ones, put together from files.
    let is_new = seed.is_multiple_of(3);
    let session = match is_new {
        true => Session::create([&[copy], &others[..1.min(others.len())]].concat(), &renderer, Arc::new(|| {})),
        false => Session::open(&copy, &renderer, Arc::new(|| {})),
    };
    if !wait(&session, |s| s.phase != Phase::Opening) {
        return Err("opening takes forever".into());
    }
    if matches!(session.status().phase, Phase::NeedsPassword { .. }) {
        session.enter_password(PASSWORD);
        wait(&session, |s| s.phase == Phase::Ready);
    }
    if session.status().phase != Phase::Ready {
        return Err(format!("cannot be opened: {:?}", session.status().phase));
    }
    let mut run = Run {
        random: Random(seed),
        session,
        renderer,
        looks: HashMap::new(),
        others,
        folder: folder.clone(),
        log: if is_new { vec!["(a new document)".to_owned()] } else { Vec::new() },
        files: 0,
        checks: 0,
    };
    let mut work = || {
        run.finish_step()?;
        for _ in 0..steps {
            run.step()?;
        }
        run.check()?;
        let last = run.new_file("last");
        run.session.save_as(&last);
        run.note("the last save");
        run.finish_step()?;
        let keys = run.keys();
        run.check_file(&last, &keys)?;
        if let Some(keep) = keep {
            std::fs::copy(&last, keep.join(format!("{seed:016x}.pdf"))).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    let outcome: Outcome = work();
    let (log, checks) = (run.log.join("\n      "), run.checks);
    drop(run);
    match outcome {
        Ok(()) => {
            // The document thread may need a moment to close its files.
            for _ in 0..50 {
                if std::fs::remove_dir_all(&folder).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(format!("fine: {checks} files compared"))
        }
        Err(e) => Err(format!("{e}\n   after these steps:\n      {log}")),
    }
}

fn main() {
    let (mut files, mut rounds, mut seed, mut steps) = (Vec::new(), 3u64, 1u64, 40usize);
    let (mut others, mut keep) = (Vec::new(), None);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("a value is missing");
        match arg.as_str() {
            "--rounds" => rounds = value().parse().unwrap(),
            "--steps" => steps = value().parse().unwrap(),
            "--seed" => seed = value().parse().unwrap(),
            "--with" => others.push(PathBuf::from(value())),
            "--keep" => keep = Some(PathBuf::from(value())),
            "--use" => {
                let (file, seed) = (PathBuf::from(value()), value().parse().unwrap());
                report(use_file(&file, seed, steps, others, keep.as_deref()));
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }
    if let Some(keep) = &keep {
        std::fs::create_dir_all(keep).unwrap();
    }
    let mut more = vec!["--steps".to_owned(), steps.to_string()];
    let path = |p: &PathBuf| p.to_string_lossy().into_owned();
    others.iter().for_each(|f| more.extend(["--with".to_owned(), path(f)]));
    keep.iter().for_each(|f| more.extend(["--keep".to_owned(), path(f)]));
    run_all(&jobs(&files, rounds, seed), |job| {
        let outcome = run_apart(&job.file, job.seed, &more);
        if outcome.starts_with("PROBLEM") {
            println!("{outcome}\n   --use {} {}", job.file.display(), job.seed);
        }
        outcome
    });
}
