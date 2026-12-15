//! The window with the settings for printing.
//!
//! Printers are asked on threads of their own: one that is switched off or far away answers slowly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, ComboBox, Context, DragValue, Key, RichText, TextEdit, Ui, vec2};
use koko_engine::pages::PageId;
use koko_engine::print::{PrintJob, Scaling};
use koko_engine::printer::{PrinterList, PrinterSetup, printers};

use crate::messages;
use crate::theme::{self, ACCENT};

/// Which pages are printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Range {
    All,
    Current,
    /// The pages that are chosen in the side panel.
    Chosen,
    /// Numbers that the user types.
    Typed,
}

/// What the threads that talk to printers have found out.
#[derive(Default)]
struct Found {
    printers: Option<PrinterList>,
    /// Settings that the user has changed in the window of the printer.
    setups: HashMap<String, PrinterSetup>,
    /// The window of the printer is open.
    waiting: bool,
    problem: Option<String>,
}

/// The pages of the document, as far as printing is concerned.
pub struct Pages {
    pub all: Vec<PageId>,
    pub current: usize,
    pub chosen: Vec<PageId>,
}

/// Settings stay the same for the next document.
pub struct PrintWindow {
    found: Arc<Mutex<Found>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    printer: Option<String>,
    range: Range,
    typed: String,
    copies: u32,
    collate: bool,
    scaling: Scaling,
    /// The document that is going to be printed: number of its session and its pages.
    subject: Option<(u64, Pages)>,
    /// A field had the keys at the end of the last frame: Enter belongs to it and does not start printing.
    keys_taken: bool,
}

impl PrintWindow {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            found: Arc::default(),
            wake,
            printer: None,
            range: Range::All,
            typed: String::new(),
            copies: 1,
            collate: true,
            scaling: Scaling::default(),
            subject: None,
            keys_taken: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.subject.is_some()
    }

    /// Opens the window for a document.
    pub fn open(&mut self, tab: u64, pages: Pages) {
        self.range = if pages.chosen.len() > 1 { Range::Chosen } else { Range::All };
        self.copies = 1;
        self.subject = Some((tab, pages));
        let (found, wake) = (self.found.clone(), self.wake.clone());
        std::thread::spawn(move || {
            let list = printers();
            found.lock().unwrap().printers = Some(list);
            wake();
        });
    }

    /// Shows the window; returns the job and its document when the user agrees. `output` is a file that gets
    /// what would go to the printer.
    pub fn show(&mut self, ctx: &Context, output: Option<&PathBuf>) -> Option<(u64, PrintJob)> {
        let (tab, pages) = self.subject.take()?;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(20.0);
        let modal = egui::Modal::new(egui::Id::unique("print")).frame(frame).show(ctx, |ui| {
            ui.set_width(440.0);
            theme::form_style(ui);
            ui.label(RichText::new("Печать").font(theme::semibold(16.0)));
            ui.add_space(8.0);
            let found = self.found.lock().unwrap();
            let (list, waiting, problem) = (found.printers.clone(), found.waiting, found.problem.clone());
            drop(found);
            ui.add_enabled_ui(!waiting, |ui| self.contents(ui, &pages, list.as_ref()))
                .inner
                .inspect(|_| {
                    if problem.is_some() {
                        self.found.lock().unwrap().problem = None
                    }
                })
                .or_else(|| {
                    if let Some(problem) = problem {
                        ui.add_space(6.0);
                        ui.colored_label(ui.visuals().error_fg_color, messages::explain(&problem));
                    }
                    None
                })
        });
        self.keys_taken = ctx.memory(|m| m.focused().is_some()) || egui::Popup::is_any_open(ctx);
        let waiting = self.found.lock().unwrap().waiting;
        match modal.inner {
            Some(true) => {
                let printer = self.printer.clone()?;
                let setup = self.found.lock().unwrap().setups.get(&printer).cloned();
                let job = PrintJob {
                    printer,
                    setup,
                    pages: self.wanted(&pages)?,
                    copies: self.copies,
                    collate: self.collate,
                    scaling: self.scaling,
                    output: output.cloned(),
                };
                return Some((tab, job));
            }
            Some(false) => return None,
            None if modal.should_close() && !waiting => return None,
            None => {}
        }
        self.subject = Some((tab, pages));
        None
    }

    /// Pages that would be printed now; `None` if what was typed makes no sense.
    fn wanted(&self, pages: &Pages) -> Option<Vec<PageId>> {
        match self.range {
            Range::All => Some(pages.all.clone()),
            Range::Current => pages.all.get(pages.current).map(|p| vec![*p]),
            Range::Chosen => Some(pages.chosen.clone()),
            Range::Typed => Some(parse(&self.typed, pages.all.len())?.into_iter().map(|i| pages.all[i]).collect()),
        }
    }

    /// `Some(true)`: print, `Some(false)`: the user gave up.
    fn contents(&mut self, ui: &mut Ui, pages: &Pages, list: Option<&PrinterList>) -> Option<bool> {
        self.printer_row(ui, list);
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(4.0);

        ui.radio_value(&mut self.range, Range::All, format!("Все страницы ({})", pages.all.len()));
        ui.radio_value(&mut self.range, Range::Current, format!("Текущая: {}", pages.current + 1));
        if pages.chosen.len() > 1 {
            let text = format!("Выбранные в панели: {}", messages::page_count(pages.chosen.len()));
            ui.radio_value(&mut self.range, Range::Chosen, text);
        }
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.range, Range::Typed, "Страницы:");
            let field = TextEdit::singleline(&mut self.typed).hint_text("1-5, 8, 11-");
            let field = ui.add(field.align(egui::Align2::LEFT_CENTER).desired_width(180.0));
            if field.gained_focus() || field.changed() {
                self.range = Range::Typed;
            }
            if self.range == Range::Typed && !self.typed.trim().is_empty() && self.wanted(pages).is_none() {
                ui.colored_label(ui.visuals().error_fg_color, "таких страниц нет");
            }
        });
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label("Копий:");
            ui.add(DragValue::new(&mut self.copies).range(1..=999).speed(0.1));
            if self.copies > 1 {
                ui.checkbox(&mut self.collate, "разложить по комплектам");
            }
        });
        ui.horizontal(|ui| {
            ui.label("Размер:");
            let names = [
                (Scaling::Shrink, "уменьшать страницы, которые не помещаются"),
                (Scaling::Fit, "по размеру листа"),
                (Scaling::Actual, "настоящий, 100 %"),
            ];
            let current = names.iter().find(|(s, _)| *s == self.scaling).map_or("", |(_, name)| name);
            ComboBox::from_id_salt("scaling").selected_text(current).width(320.0).show_ui(ui, |ui| {
                for (scaling, name) in names {
                    ui.selectable_value(&mut self.scaling, scaling, name);
                }
            });
        });

        ui.add_space(14.0);
        let count = self.wanted(pages).map_or(0, |p| p.len());
        let can_print = self.printer.is_some() && count > 0;
        let mut answer = None;
        ui.horizontal(|ui| {
            let label = format!("Напечатать: {}", messages::page_count(count));
            let button = egui::Button::new(RichText::new(label).color(egui::Color32::WHITE)).fill(ACCENT);
            if ui.add_enabled(can_print, button.min_size(vec2(0.0, 30.0))).clicked() {
                answer = Some(true);
            }
            if ui.add(egui::Button::new("Отмена").min_size(vec2(0.0, 30.0))).clicked() {
                answer = Some(false);
            }
        });
        if can_print && !self.keys_taken && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
            answer = Some(true);
        }
        answer
    }

    fn printer_row(&mut self, ui: &mut Ui, list: Option<&PrinterList>) {
        let Some(list) = list else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Поиск принтеров…");
            });
            return;
        };
        if self.printer.as_ref().is_none_or(|p| !list.names.contains(p)) {
            self.printer = list.usual.or((!list.names.is_empty()).then_some(0)).map(|i| list.names[i].clone());
        }
        let Some(current) = self.printer.clone() else {
            ui.label("В Windows не установлено ни одного принтера.");
            return;
        };
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("printer").selected_text(&current).width(310.0).truncate().show_ui(ui, |ui| {
                for name in &list.names {
                    ui.selectable_value(&mut self.printer, Some(name.clone()), name);
                }
            });
            let hint = "Бумага, качество, печать на обеих сторонах";
            if ui.button("Свойства…").on_hover_text(hint).clicked() {
                self.change_setup(current);
            }
        });
    }

    /// Opens the settings window of the printer, which belongs to the window of the program.
    fn change_setup(&self, printer: String) {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetActiveWindow() -> isize;
        }
        let owner = unsafe { GetActiveWindow() };
        let (found, wake) = (self.found.clone(), self.wake.clone());
        let known = {
            let mut found = found.lock().unwrap();
            (found.waiting, found.problem) = (true, None);
            found.setups.get(&printer).cloned()
        };
        std::thread::spawn(move || {
            let setup = known.map_or_else(|| PrinterSetup::new(&printer), Ok);
            let changed = setup.and_then(|mut setup| Ok(setup.change(owner)?.then_some(setup)));
            let mut found = found.lock().unwrap();
            found.waiting = false;
            match changed {
                Ok(Some(setup)) => drop(found.setups.insert(printer, setup)),
                Ok(None) => {}
                Err(e) => found.problem = Some(e.message),
            }
            drop(found);
            wake();
        });
    }
}

/// Understands "1-3, 7, 10-": numbers from 1 to `count`. Returns positions without repetitions, or nothing if
/// something else was typed.
fn parse(text: &str, count: usize) -> Option<Vec<usize>> {
    let mut pages = Vec::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let number = |text: &str, missing: usize| match text.trim() {
            "" => Some(missing),
            digits => digits.parse::<usize>().ok().filter(|n| (1..=count).contains(n)),
        };
        let (first, last) = match part.split_once(['-', '–', '—']) {
            Some((first, last)) if !(first.trim().is_empty() && last.trim().is_empty()) => {
                (number(first, 1)?, number(last, count)?)
            }
            Some(_) => return None,
            None => (number(part, 0)?, number(part, 0)?),
        };
        pages.extend(first.min(last) - 1..first.max(last));
    }
    pages.sort_unstable();
    pages.dedup();
    (!pages.is_empty()).then_some(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_numbers_are_understood() {
        assert_eq!(parse("1-3, 7", 10), Some(vec![0, 1, 2, 6]));
        assert_eq!(parse("8-; 2 ,2, 1–2", 10), Some(vec![0, 1, 7, 8, 9]));
        assert_eq!(parse("-2", 5), Some(vec![0, 1]));
        assert_eq!(parse("3-1", 5), Some(vec![0, 1, 2]));
        for wrong in ["", " , ", "0", "6", "2-9", "x", "1 2", "-", "1-2-3"] {
            assert_eq!(parse(wrong, 5), None, "{wrong:?}");
        }
    }
}
