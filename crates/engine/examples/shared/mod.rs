//! What the programs with random checks have in common.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kokodoc_engine::session::{Session, Status};

/// Small pseudo-random generator (xorshift), so that every run can be repeated.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below.max(1) as u64) as usize
    }

    pub fn real(&mut self, from: f32, to: f32) -> f32 {
        from + (to - from) * self.next(10_000) as f32 / 10_000.0
    }
}

/// A run that takes longer than this hangs.
const PATIENCE: Duration = Duration::from_secs(20);
const TOTAL_PATIENCE: Duration = Duration::from_secs(120);

/// Waits until a condition holds; `false` if it takes too long.
pub fn wait(session: &Session, what: impl Fn(&Status) -> bool) -> bool {
    let start = Instant::now();
    while !what(&session.status()) {
        if start.elapsed() > PATIENCE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Waits for something that is read in the background.
pub fn read<T>(what: &str, get: impl Fn() -> Option<T>) -> Result<T, String> {
    let start = Instant::now();
    loop {
        if let Some(value) = get() {
            return Ok(value);
        }
        if start.elapsed() > PATIENCE {
            return Err(format!("{what} takes forever"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Waits until the document thread has done everything it was asked for.
pub fn settle(session: &Session) -> Result<(), String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    session.when_done(move || {
        let _ = sender.send(());
    });
    receiver.recv_timeout(PATIENCE).map_err(|_| "no answer from the document")?;
    if wait(session, |s| s.busy.is_none()) { Ok(()) } else { Err("the document is busy forever".into()) }
}

/// A file to be used in a process of its own, so that crashes and endless loops are noticed.
pub struct Job {
    pub file: PathBuf,
    pub seed: u64,
}

/// One job per file and round.
pub fn jobs(files: &[PathBuf], rounds: u64, seed: u64) -> Vec<Job> {
    let mut jobs = Vec::new();
    for (number, file) in files.iter().enumerate() {
        for round in 0..rounds {
            let seed = (seed * 1_000_003 + number as u64 * 1009 + round).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            jobs.push(Job { file: file.clone(), seed });
        }
    }
    jobs
}

/// Runs jobs in parallel and counts the outcomes by their first words. The process ends with an error if there was a
/// problem.
pub fn run_all(jobs: &[Job], run: impl Fn(&Job) -> String + Sync) {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::<String, usize>::new());
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let outcome = run(job);
                    *results.lock().unwrap().entry(outcome.split(':').next().unwrap().to_owned()).or_default() += 1;
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    println!("{results:?}");
    if results.keys().any(|outcome| outcome.starts_with("PROBLEM")) {
        std::process::exit(1);
    }
}

/// Starts this program again as `... --use FILE SEED` and describes how that ended.
pub fn run_apart(file: &Path, seed: u64, more: &[String]) -> String {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(more)
        .arg("--use")
        .arg(file)
        .arg(seed.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > TOTAL_PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return "PROBLEM: it takes forever".into();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let output = child.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let errors = String::from_utf8_lossy(&output.stderr);
    let panics: Vec<&str> = errors.lines().filter(|l| l.contains("panicked") || l.contains("overflow")).collect();
    if status.success() && panics.is_empty() {
        return said;
    }
    format!("PROBLEM: {said} exit code {:#x} {}", status.code().unwrap_or(0), panics.join(" | "))
}

/// The other side of [`run_apart`]: prints the result and ends this process.
pub fn report(result: Result<String, String>) -> ! {
    match result {
        Ok(result) => println!("{result}"),
        Err(e) => println!("PROBLEM {e}"),
    }
    // Threads that never end must not keep the process alive.
    std::process::exit(0)
}
