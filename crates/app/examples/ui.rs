//! Drives the real interface without a window and saves screenshots.
//!
//! `cargo run --release -p kokodoc --example ui -- [--size 1280x860] [--scale 1.0] [--dark] SCRIPT`
//!
//! The script is a text file or `-` for standard input, one command per line:
//!
//! ```text
//! open testdata/generated/real/edge-article.pdf
//! settle                      wait until everything is drawn
//! shot out/first.png          save a screenshot
//! click 100 200               also: rclick, dclick, tclick, move, press, release
//! click "Открыть файл"        by accessible name; a part of it is enough
//! drag 100 200 300 260
//! wheel 0 -300                scroll; `zoom 1.2` is Ctrl+wheel
//! key Ctrl+F                  names as in egui::Key
//! hold Ctrl+Shift             keys held during the following mouse actions; `hold none`
//! type привет
//! paste "one\ntwo"            like Ctrl+V; `\n` is a line break
//! paste picture 300 200       a half-transparent picture of this size comes from the clipboard
//! steps 5                     let some frames pass; `wait 500` the same for so many milliseconds
//! glide 900 400 60            move the mouse in 60 steps and measure UI processing, excluding the GPU
//! glide 900 400 60 render     also draw and read back each frame, without saving any images
//! page 5000                   go to a page and wait until it is drawn
//! browse 1 100 1              go through pages: from, to, step
//! memory                      print the memory used by the program
//! hits                        print the number of search results
//! answer FILE...              the next file dialog answers with these files instead of appearing
//! print-to FILE               print jobs go to this file; scripts never use a real printer
//! drop FILE... 100 200        files are dropped at this place; `hover` only holds them there
//! status                      print what the program knows about the document
//! quit                        close the window like with its cross; prints whether the program agrees
//! echo text                   print a text
//! time                        print how long the last `open`, `page` or `settle` took
//! ```

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, TouchPhase, pos2, vec2};
use eframe::egui_wgpu;
use egui_kittest::{Harness, kittest::Queryable, wgpu::WgpuTestRenderer};
use kokodoc::App;
use kokodoc::settings::Settings;

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut size, mut scale, mut dark, mut script) = (vec2(1280.0, 860.0), 1.0f32, false, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--size" => {
                let value = args.next().unwrap();
                let (w, h) = value.split_once('x').unwrap();
                size = vec2(w.parse().unwrap(), h.parse().unwrap());
            }
            "--scale" => scale = args.next().unwrap().parse().unwrap(),
            "--dark" => dark = true,
            _ => script = Some(arg),
        }
    }
    let script = match script.as_deref() {
        None | Some("-") => std::io::read_to_string(std::io::stdin()).unwrap(),
        Some(file) => std::fs::read_to_string(file).unwrap(),
    };
    // Windows PowerShell begins UTF-8 files with a mark.
    let script = script.trim_start_matches('\u{feff}');
    let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    // The same as in the window; the harness would smooth pictures in its own way.
    let options = egui_wgpu::RendererOptions { dithering: false, ..Default::default() };
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(scale)
        .with_theme(theme)
        .with_max_steps(64)
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .renderer(WgpuTestRenderer::with_render_options(options))
        .build_eframe(|cc| App::new(&cc.egui_ctx, Vec::new(), Settings::in_memory()));
    let unexpected = std::env::temp_dir().join("kokodoc-unexpected-print.pdf");
    harness.state_mut().prepare_print_output(unexpected);
    let mut last = Duration::ZERO;
    let mut held = Modifiers::NONE;
    for line in script.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let words = split(line);
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        match words[..] {
            ["open", file] => {
                harness.state_mut().open(&PathBuf::from(file));
                last = settle(&mut harness);
            }
            ["settle"] => last = settle(&mut harness),
            ["time"] => println!("{:.0} ms", last.as_secs_f64() * 1e3),
            ["page", n] => {
                harness.state_mut().go_to_page(n.parse().unwrap());
                last = settle(&mut harness);
            }
            ["answer", ref files @ ..] => {
                harness.state_mut().prepare_answer(files.iter().map(PathBuf::from).collect());
            }
            [what @ ("drop" | "hover"), ref files @ .., x, y] => {
                harness.event(Event::PointerMoved(point(x, y)));
                let input = harness.input_mut();
                input.hovered_files.clear();
                for file in files {
                    if what == "drop" {
                        input.dropped_files.push(std::sync::Arc::new(Dropped(file.into())));
                    } else {
                        input.hovered_files.push(egui::HoveredFile { path: Some(file.into()), ..Default::default() });
                    }
                }
                harness.run_steps(2);
            }
            ["print-to", file] => {
                harness.state_mut().prepare_print_output(std::path::absolute(file).unwrap());
            }
            ["quit"] => {
                let viewport = harness.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default();
                viewport.events.push(egui::ViewportEvent::Close);
                harness.run_steps(1);
                let output = harness.output().viewport_output.get(&egui::ViewportId::ROOT);
                let stays = output.is_some_and(|v| v.commands.contains(&egui::ViewportCommand::CancelClose));
                println!("{}", if stays { "the window stays open" } else { "the window closes" });
            }
            ["status"] => match harness.state().status() {
                Some(s) => {
                    let path = s.path.as_ref().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
                    println!(
                        "{:?} {path:?}: {} pages, modified {}, undo {:?}, redo {:?}, needs a name {}, signed {}",
                        s.phase,
                        s.pages.len(),
                        s.modified,
                        s.undo,
                        s.redo,
                        s.needs_name,
                        s.signed
                    );
                }
                None => println!("no document"),
            },
            ["hits"] => println!("{} results", harness.state().hit_count()),
            ["memory"] => {
                let query = format!("(Get-Process -Id {}).PrivateMemorySize64 / 1MB", std::process::id());
                let out =
                    std::process::Command::new("powershell").args(["-NoProfile", "-Command", &query]).output().unwrap();
                println!(
                    "memory {:.0} MB",
                    String::from_utf8_lossy(&out.stdout).trim().replace(',', ".").parse::<f64>().unwrap()
                );
            }
            ["browse", from, to, step] => {
                // Looks at every page for a moment, like somebody who leafs through the document.
                let start = Instant::now();
                let (from, to, step): (usize, usize, usize) =
                    (from.parse().unwrap(), to.parse().unwrap(), step.parse().unwrap());
                let mut slowest = Duration::ZERO;
                for page in (from..=to).step_by(step) {
                    harness.state_mut().go_to_page(page);
                    slowest = slowest.max(settle(&mut harness));
                }
                let count = (to - from) / step + 1;
                println!(
                    "{count} pages, {:.0} ms each, slowest {:.0} ms",
                    start.elapsed().as_secs_f64() * 1e3 / count as f64,
                    slowest.as_secs_f64() * 1e3
                );
            }
            ["echo", ..] => println!("{}", line["echo".len()..].trim_start()),
            ["steps", n] => harness.run_steps(n.parse().unwrap()),
            ["wait", ms] => {
                let end = Instant::now() + Duration::from_millis(ms.parse().unwrap());
                while Instant::now() < end {
                    harness.run_steps(1);
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            ["glide", x, y, n] | ["glide", x, y, n, "render"] => {
                let (from, to, n) = (pointer(&harness), point(x, y), n.parse::<u32>().unwrap());
                let render = words.len() == 5;
                let (mut longest, mut total, mut unfinished) = (Duration::ZERO, Duration::ZERO, 0);
                for i in 1..=n {
                    let start = Instant::now();
                    harness.event(Event::PointerMoved(from + (to - from) * (i as f32 / n as f32)));
                    harness.run_steps(1);
                    if render {
                        harness.render().expect("cannot render");
                    }
                    let took = start.elapsed();
                    (longest, total) = (longest.max(took), total + took);
                    unfinished += u32::from(!harness.state().is_settled());
                    std::thread::sleep(Duration::from_millis(16).saturating_sub(took));
                }
                let ms = |d: Duration| d.as_secs_f64() * 1e3;
                let measured = if render { "UI + render + readback" } else { "UI only" };
                println!("{n} frames ({measured}): {:.1} ms on average, {:.1} at most", ms(total / n), ms(longest));
                println!("something was still being drawn in {unfinished} of them");
            }
            ["shot", file] => {
                let mut image = harness.render().expect("cannot render");
                let background = background(&harness);
                for pixel in image.pixels_mut() {
                    let rest = 255.0 - f32::from(pixel[3]);
                    for (value, below) in pixel.0.iter_mut().zip(background) {
                        *value = (f32::from(*value) + below * rest).round() as u8;
                    }
                }
                if let Some(dir) = PathBuf::from(file).parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                image.save(file).expect("cannot save the screenshot");
                println!("saved {file}");
            }
            ["click" | "rclick" | "dclick" | "tclick" | "move" | "press" | "release", ref place @ ..] => {
                let at = locate(&harness, place);
                act(&mut harness, held, words[0], at);
            }
            ["drag", x0, y0, x1, y1] => {
                let (from, to) = (point(x0, y0), point(x1, y1));
                act(&mut harness, held, "press", from);
                for i in 1..=8 {
                    act(&mut harness, held, "move", from + (to - from) * (i as f32 / 8.0));
                }
                act(&mut harness, held, "release", to);
            }
            ["wheel", x, y] => {
                let delta = vec2(x.parse().unwrap(), y.parse().unwrap());
                let modifiers = held;
                harness.event(Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta,
                    phase: TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers,
                });
                harness.run_steps(12);
            }
            ["zoom", factor] => {
                harness.event(Event::Zoom(factor.parse().unwrap()));
                harness.run_steps(2);
            }
            ["key", combination] => {
                let (modifiers, key) = shortcut(combination);
                if key == Key::C && modifiers.command {
                    harness.event(Event::Copy);
                } else if key == Key::X && modifiers.command {
                    harness.event(Event::Cut);
                } else {
                    harness.key_press_modifiers(modifiers, key);
                }
                for _ in 0..1500 {
                    harness.run_steps(1);
                    if let Some(text) = copied(&harness) {
                        println!(
                            "clipboard: {} characters, {:?}",
                            text.chars().count(),
                            text.chars().take(160).collect::<String>()
                        );
                        break;
                    }
                    if !(key == Key::C && modifiers.command) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                harness.run_steps(1);
            }
            ["hold", "none"] => held = Modifiers::NONE,
            ["hold", keys] => held = shortcut(&format!("{keys}+A")).0,
            ["type", ..] => {
                harness.event(Event::Text(line["type".len()..].trim_start().to_owned()));
                harness.run_steps(2);
            }
            ["paste", "picture", w, h] => {
                let size: [usize; 2] = [w.parse().unwrap(), h.parse().unwrap()];
                let pixel = |i: usize| {
                    let (x, y) = (i % size[0] * 255 / size[0], i / size[0] * 255 / size[1]);
                    [x as u8, 160, y as u8, if x > 127 { 128 } else { 255 }]
                };
                let rgba: Vec<u8> = (0..size[0] * size[1]).flat_map(pixel).collect();
                let image = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                harness.event(Event::PasteImage(std::sync::Arc::new(image)));
                harness.run_steps(2);
            }
            ["paste", text] => {
                harness.event(Event::Paste(text.replace("\\n", "\n")));
                harness.run_steps(2);
            }
            _ => panic!("unknown command: {line}"),
        }
    }
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// Splits a line into words; quotes keep words together.
fn split(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let (mut word, mut quoted, mut any) = (String::new(), false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
}

fn point(x: &str, y: &str) -> Pos2 {
    pos2(x.parse().unwrap(), y.parse().unwrap())
}

fn locate(harness: &Harness<App>, place: &[&str]) -> Pos2 {
    match place {
        [x, y] if x.parse::<f32>().is_ok() => point(x, y),
        [name] => {
            // An exact name wins over one that only contains the text.
            let exact: Vec<_> = harness.query_all_by_label(name).collect();
            let nodes = if exact.is_empty() { harness.query_all_by_label_contains(name).collect() } else { exact };
            assert!(!nodes.is_empty(), "nothing is called {name:?}");
            nodes[0].rect().center()
        }
        _ => panic!("where? {place:?}"),
    }
}

fn act(harness: &mut Harness<App>, modifiers: Modifiers, what: &str, at: Pos2) {
    let button = if what == "rclick" { PointerButton::Secondary } else { PointerButton::Primary };
    harness.event_modifiers(Event::PointerMoved(at), modifiers);
    harness.run_steps(1);
    let clicks = match what {
        "click" | "rclick" => 1,
        "dclick" => 2,
        "tclick" => 3,
        _ => 0,
    };
    let mut send = |pressed: bool| {
        harness.event_modifiers(Event::PointerButton { pos: at, button, pressed, modifiers }, modifiers);
        harness.run_steps(1);
    };
    for _ in 0..clicks {
        send(true);
        send(false);
    }
    match what {
        "press" => send(true),
        "release" => send(false),
        _ => {}
    }
    harness.run_steps(1);
}

fn shortcut(text: &str) -> (Modifiers, Key) {
    let mut modifiers = Modifiers::NONE;
    let mut parts = text.split('+').collect::<Vec<_>>();
    let key = parts.pop().unwrap();
    for part in parts {
        modifiers |= match part {
            "Ctrl" => Modifiers::COMMAND | Modifiers::CTRL,
            "Shift" => Modifiers::SHIFT,
            "Alt" => Modifiers::ALT,
            _ => panic!("unknown modifier {part}"),
        };
    }
    (modifiers, Key::from_name(key).unwrap_or_else(|| panic!("unknown key {key}")))
}

fn copied(harness: &Harness<App>) -> Option<String> {
    harness.output().platform_output.commands.iter().find_map(|c| match c {
        egui::OutputCommand::CopyText(text) => Some(text.clone()),
        _ => None,
    })
}

/// The real window is filled with this color before anything is drawn, the harness leaves it transparent.
fn background(harness: &Harness<App>) -> [f32; 4] {
    eframe::App::clear_color(harness.state(), &harness.ctx.global_style().visuals)
}

fn pointer(harness: &Harness<App>) -> Pos2 {
    harness.ctx.pointer_latest_pos().expect("the mouse has not been moved yet")
}

/// Runs frames until all background work has arrived on screen; returns how long it took.
fn settle(harness: &mut Harness<App>) -> Duration {
    let start = Instant::now();
    let mut quiet = 0;
    let trace = std::env::var_os("UI_TRACE").is_some();
    let mut finished = start;
    while start.elapsed() < Duration::from_secs(120) {
        let frame = Instant::now();
        harness.run_steps(1);
        if trace {
            println!(
                "  {:6.0} ms: frame took {:.1} ms",
                start.elapsed().as_secs_f64() * 1e3,
                frame.elapsed().as_secs_f64() * 1e3
            );
        }
        if harness.state().is_settled() {
            if quiet == 0 {
                finished = Instant::now();
            }
            quiet += 1;
            // Zoom changes are drawn after a pause, so a single quiet frame proves nothing.
            if quiet > 10 {
                // The harness hands pictures to the graphics card only when it renders; until then they pile up,
                // and each one takes longer than in a real window.
                harness.render().expect("cannot render");
                return finished - start;
            }
        } else {
            quiet = 0;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    panic!("the program did not come to rest");
}
