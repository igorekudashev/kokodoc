//! Drives the real interface without a window and saves screenshots.
//!
//! `cargo run --release -p koko-pdf --example ui -- [--size 1280x860] [--scale 1.0] [--dark] SCRIPT`
//!
//! The script is a text file or `-` for standard input, one command per line:
//!
//! ```text
//! open testdata/generated/real/edge-article.pdf
//! settle                      wait until everything is drawn
//! shot out/first.png          save a screenshot
//! click 100 200               also: rclick, dclick, tclick, move, press, release
//! click "Открыть файл"        by accessible name (a part of it is enough)
//! drag 100 200 300 260
//! wheel 0 -300                scroll; `zoom 1.2` is Ctrl+wheel
//! key Ctrl+F                  names as in egui::Key
//! hold Ctrl+Shift             keys held during the following mouse actions; `hold none`
//! type привет
//! steps 5                     let some frames pass
//! page 5000                   go to a page and wait until it is drawn
//! browse 1 100 1              go through pages: from, to, step
//! memory                      print the memory used by the program
//! hits                        print the number of search results
//! echo text                   print a text
//! time                        print how long the last `open`, `page` or `settle` took
//! ```

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, TouchPhase, pos2, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use koko_pdf::App;
use koko_pdf::settings::Settings;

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
    let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(scale)
        .with_theme(theme)
        .with_max_steps(64)
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .wgpu()
        .build_eframe(|cc| App::new(&cc.egui_ctx, Vec::new(), Settings::in_memory()));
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
                    // The harness hands textures to the graphics card only when it renders.
                    harness.render().expect("cannot render");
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
            ["shot", file] => {
                let image = harness.render().expect("cannot render");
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
            _ => panic!("unknown command: {line}"),
        }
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
            let nodes: Vec<_> = harness.get_all_by_label_contains(name).collect();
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
                return finished - start;
            }
        } else {
            quiet = 0;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    panic!("the program did not come to rest");
}
