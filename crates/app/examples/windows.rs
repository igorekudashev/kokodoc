//! End-to-end test of real deferred windows. Drives only this app's input, never the system pointer.
//! Run with an unmodified PDF and VSDX. Files are only viewed; settings are in memory.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Context, Event, PointerButton, Pos2, RawInput, ViewportId, pos2, vec2};
use kokodoc::{App, settings::Settings};

const ROOT: ViewportId = ViewportId::ROOT;

struct Test {
    app: App,
    wake: Arc<Mutex<ViewportId>>,
    started: Instant,
    next: Instant,
    step: usize,
    first: ViewportId,
    second: ViewportId,
    pdf: String,
    diagram: String,
}

fn drag(input: &mut RawInput, step: usize, end: Pos2) {
    let at = pos2(31., 18.);
    let pos = match step {
        0 | 1 => at,
        2 => at + vec2(25., 45.),
        _ => end,
    };
    input.events.push(Event::PointerMoved(pos));
    if step == 1 || step == 4 {
        input.events.push(Event::PointerButton {
            pos,
            pressed: step == 1,
            button: PointerButton::Primary,
            modifiers: Default::default(),
        });
    }
}

impl eframe::App for Test {
    fn raw_input_hook(&mut self, ctx: &Context, input: &mut RawInput) {
        eframe::App::raw_input_hook(&mut self.app, ctx, input);
        assert!(
            self.started.elapsed().as_secs() < 15,
            "timed out during step {} at {:?}, target={:?}",
            self.step,
            input.viewport_id,
            *self.wake.lock().unwrap()
        );
        let id = input.viewport_id;
        let ids = input.viewports.keys().copied().collect::<Vec<_>>();
        if matches!(self.step, 5 | 15)
            && let Some(&v) = ids.iter().find(|&&id| id != ROOT)
        {
            self.first = v;
        }
        let names =
            || ids.iter().map(|id| input.viewports[id].title.as_deref().unwrap_or_default()).collect::<Vec<_>>();
        // Split PDF, dock it back, split VSDX, dock the last root tab into it, split
        // once more with a hidden root, then close the children independently.
        let source = match self.step {
            5..=9 | 20..=25 => self.first,
            26 => self.second,
            _ => ROOT,
        };
        if self.step >= 27 {
            *self.wake.lock().unwrap() = ROOT;
            return;
        }
        let delay = Duration::from_millis(45);
        *self.wake.lock().unwrap() = source;
        if Instant::now() < self.next || source != id {
            return;
        }
        if self.step.is_multiple_of(5) || self.step > 25 {
            println!("step {}, {} viewports, {:?}", self.step, ids.len(), names());
        }
        let child = || ids.iter().copied().find(|&v| v != ROOT && v != self.first).expect("no new window");
        let title = |id| input.viewports[&id].title.as_deref().unwrap_or_default();
        match self.step {
            0 => assert!(title(ROOT).starts_with(&self.diagram)),
            5 => assert!(title(id).starts_with(&self.pdf)),
            10 => {
                assert!(title(ROOT).starts_with(&self.pdf));
                assert_eq!(ids.len(), 1);
            }
            15 => assert!(title(self.first).starts_with(&self.diagram)),
            20 => assert!(title(id).starts_with(&self.pdf)),
            25 => {
                self.second = child();
                assert!(title(self.second).starts_with(&self.diagram));
            }
            26 => assert_eq!(ids.len(), 2),
            _ => {}
        }
        if self.step >= 25 {
            input.viewports.get_mut(&id).unwrap().events.push(egui::ViewportEvent::Close);
        } else {
            let from = input.viewport().inner_rect.unwrap().min;
            let position = |other| input.viewports[&other].inner_rect.unwrap().min - from;
            let end = match self.step / 5 {
                1 => pos2(240., 18.) + position(ROOT),
                3 => pos2(440., 18.) + position(self.first),
                _ => pos2(478., 185.),
            };
            if self.step == 15 {
                ctx.send_viewport_cmd_to(ROOT, egui::ViewportCommand::Focus);
            }
            drag(input, self.step % 5, end);
        }
        self.step += 1;
        if matches!(self.step, 5 | 10 | 15) {
            *self.wake.lock().unwrap() = ROOT;
        }
        self.next = Instant::now()
            + if self.step.is_multiple_of(5) || self.step >= 25 { Duration::from_millis(420) } else { delay };
    }

    fn logic(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.app.logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        eframe::App::ui(&mut self.app, ui, frame);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.app.clear_color(visuals)
    }

    fn on_exit(&mut self) {
        self.app.on_exit();
        assert_eq!(self.step, 27, "application exited early");
    }
}

fn main() -> eframe::Result {
    let files: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    assert_eq!(files.len(), 2, "usage: windows sample.pdf sample.vsdx");
    let [pdf, diagram] = [0, 1].map(|i| files[i].file_name().unwrap().to_string_lossy().to_string());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_position([20., 25.]).with_inner_size([740., 560.]),
        persist_window: false,
        dithering: false,
        ..Default::default()
    };
    eframe::run_native(
        "kokodoc-test",
        options,
        Box::new(move |cc| {
            let started = Instant::now();
            // Keep the event loop advancing when no hardware input is pending.
            let ctx = cc.egui_ctx.clone();
            let wake = Arc::new(Mutex::new(ROOT));
            let target = wake.clone();
            std::thread::spawn(move || {
                while started.elapsed().as_secs() <= 16 {
                    std::thread::sleep(Duration::from_millis(65));
                    let id = *target.lock().unwrap();
                    ctx.request_repaint_of(id);
                }
            });
            Ok(Box::new(Test {
                app: App::new(&cc.egui_ctx, files, Settings::in_memory()),
                started,
                wake,
                next: started + Duration::from_millis(650),
                step: 0,
                first: ROOT,
                second: ROOT,
                pdf,
                diagram,
            }))
        }),
    )
}
