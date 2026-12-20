//! Developer switch: opens the results screen on fake data, and can time scrolling and
//! filtering on a 1,000,000-entry result. Nothing here runs unless `FOLDER_LOOKUP_DEMO` is set.
//!
//! `FOLDER_LOOKUP_DEMO` is a comma list, for example
//! `entries=1000000,theme=dark,search=mp4,bench=1`:
//!
//! * `entries=N` entries in the fake result (default 100,000)
//! * `theme=light|dark`
//! * `kind=quick` an approximate result; `state=cancelled|limit|memory|disconnected` a partial one
//! * `search=TEXT`, `min=N` (megabytes), `max=N` (megabytes): start with that search or filter
//! * `open=1` open the first folder and select its first item
//! * `show=export|export-refused|export-notice|export-done|export-failed|export-writing|compare|
//!   compare-one|compare-same|missing|alert` opens that dialog, screen or alert on top;
//!   `root=D:\\` scans a whole drive
//! * `bench=1` run the timing script, print the report to stderr
//!   and close the window

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use folder_lookup::core::contract::{
    PartialReason, ResultState, ResultsSource, ScanKind, ScanMode, ScanResult, SizeUnit, SortKey,
};
use folder_lookup::core::fake::{FakeOptions, FakeTree};
use iced::mouse::ScrollDelta;

use super::filter_bar;
use super::results::{self, Key, Message};
use super::theme::ThemeChoice;

pub struct Demo {
    pub theme: ThemeChoice,
    entries: usize,
    kind: ScanKind,
    state: ResultState,
    search: String,
    min: String,
    max: String,
    open_first: bool,
    /// Which dialog, screen or alert to show on top (F6, F7).
    pub show: String,
    root: PathBuf,
    bench: Option<Bench>,
}

pub fn from_env() -> Option<Demo> {
    let spec = std::env::var("FOLDER_LOOKUP_DEMO").ok()?;
    let mut d = Demo {
        theme: ThemeChoice::Light,
        entries: 100_000,
        kind: ScanKind::Full,
        state: ResultState::Complete,
        search: String::new(),
        min: String::new(),
        max: String::new(),
        open_first: false,
        show: String::new(),
        root: PathBuf::from("D:\\Projects"),
        bench: None,
    };
    for part in spec.split(',') {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        match k.trim() {
            "entries" => d.entries = v.trim().parse().unwrap_or(d.entries),
            "theme" => {
                d.theme = if v.trim() == "dark" {
                    ThemeChoice::Dark
                } else {
                    ThemeChoice::Light
                }
            }
            "kind" => {
                if v.trim() == "quick" {
                    d.kind = ScanKind::Quick;
                }
            }
            "state" => {
                d.state = match v.trim() {
                    "cancelled" => ResultState::Partial(PartialReason::Cancelled),
                    "limit" => ResultState::Partial(PartialReason::NormalModeLimit),
                    "memory" => ResultState::Partial(PartialReason::MemoryLimit),
                    "disconnected" => ResultState::Partial(PartialReason::Disconnected),
                    _ => ResultState::Complete,
                }
            }
            "search" => d.search = v.to_string(),
            "min" => d.min = v.to_string(),
            "max" => d.max = v.to_string(),
            "show" => d.show = v.trim().to_string(),
            "root" => d.root = PathBuf::from(v.trim()),
            "open" => d.open_first = v.trim() == "1",
            "bench" => {
                if v.trim() == "1" {
                    d.bench = Some(Bench::new());
                }
            }
            _ => {}
        }
    }
    Some(d)
}

impl Demo {
    /// Builds the fake result and applies the requested search, filter and selection.
    pub fn open(&self) -> results::State {
        let started = Instant::now();
        let tree = FakeTree::generate(&FakeOptions {
            entries: self.entries,
            root_path: self.root.clone(),
            whole_drive: self.root.parent().is_none(),
            scan_kind: self.kind,
            mode: ScanMode::Normal,
            state: self.state,
            ..FakeOptions::default()
        });
        let summary = tree.summary();
        let mut state = results::State::new(vec![ScanResult {
            summary,
            source: Arc::new(tree),
        }]);
        eprintln!(
            "demo: {} entries built in {:.0} ms",
            self.entries,
            started.elapsed().as_secs_f64() * 1000.0
        );
        let idle = Duration::from_secs(60);
        state.wait_idle(idle);
        let filter = |state: &mut results::State, m: filter_bar::Message| {
            state.update(Message::Filter(m));
            state.wait_idle(idle);
        };
        if !self.search.is_empty() {
            filter(&mut state, filter_bar::Message::Search(self.search.clone()));
        }
        if !self.min.is_empty() {
            filter(&mut state, filter_bar::Message::Min(self.min.clone()));
        }
        if !self.max.is_empty() {
            filter(&mut state, filter_bar::Message::Max(self.max.clone()));
        }
        if self.open_first {
            state.key(Key::Down);
            state.key(Key::Right);
            state.wait_idle(idle);
            state.key(Key::Down);
        }
        state
    }

    pub fn benchmarking(&self) -> bool {
        self.bench.is_some()
    }

    /// One 16 ms step of the timing script. Returns true when the script is finished.
    pub fn bench_tick(&mut self, now: Instant, browser: &mut results::State) -> bool {
        match &mut self.bench {
            Some(b) => b.tick(now, browser),
            None => false,
        }
    }
}

#[derive(Clone)]
enum Step {
    /// Send these messages, then time how long until the new list is ready.
    Op(&'static str, Vec<Message>),
    /// Scroll `lines` wheel lines per tick for `ticks` ticks and record the tick gaps.
    Scroll(&'static str, f32, u32),
    /// Jump with the slider.
    Jump(&'static str, bool),
}

struct Bench {
    steps: Vec<Step>,
    at: usize,
    script_start: Option<Instant>,
    op_start: Option<Instant>,
    ticks_done: u32,
    last_tick: Option<Instant>,
    gaps: Vec<f64>,
    report: Vec<String>,
}

impl Bench {
    fn new() -> Self {
        use filter_bar::{Message as F, Unit};
        let f = |m: F| Message::Filter(m);
        let steps = vec![
            Step::Op(
                "list every entry (size from 0 B: flat list of the whole result)",
                vec![f(F::MinUnit(Unit(SizeUnit::B))), f(F::Min("0".into()))],
            ),
            Step::Scroll("wheel, 24 rows per 16 ms tick, 4 s", -8.0, 250),
            Step::Scroll(
                "fast fling, 4000 rows per tick (whole list in ~4 s)",
                -1333.0,
                260,
            ),
            Step::Jump("slider to the last row", true),
            Step::Jump("slider back to the first row", false),
            Step::Op(
                "search \"mp4\" on top of the size filter",
                vec![f(F::Search("mp4".into()))],
            ),
            Step::Op(
                "sort the matches by size",
                vec![Message::SortBy(SortKey::Size)],
            ),
            Step::Op(
                "search \"a\" (many matches)",
                vec![f(F::Search("a".into()))],
            ),
            Step::Op("clear search and filter (tree returns)", vec![f(F::Clear)]),
            Step::Op(
                "sort the tree by size",
                vec![Message::SortBy(SortKey::Size)],
            ),
        ];
        Self {
            steps,
            at: 0,
            script_start: None,
            op_start: None,
            ticks_done: 0,
            last_tick: None,
            gaps: Vec::new(),
            report: Vec::new(),
        }
    }

    fn tick(&mut self, now: Instant, browser: &mut results::State) -> bool {
        browser.poll();
        let gap = self
            .last_tick
            .map(|t| now.duration_since(t).as_secs_f64() * 1000.0);
        self.last_tick = Some(now);
        // Give the window a moment to open before the script starts.
        let start = *self.script_start.get_or_insert(now);
        if now.duration_since(start) < Duration::from_millis(1500) {
            return false;
        }
        let Some(step) = self.steps.get(self.at).cloned() else {
            self.finish();
            return true;
        };
        match step {
            Step::Op(label, messages) => {
                if self.ticks_done == 0 {
                    for m in messages {
                        browser.update(m);
                    }
                    self.ticks_done = 1;
                    self.op_start = Some(now);
                    self.gaps.clear();
                } else if browser.pending() {
                    if let Some(g) = gap {
                        self.gaps.push(g);
                    }
                } else {
                    let ms = now
                        .duration_since(self.op_start.unwrap_or(now))
                        .as_secs_f64()
                        * 1000.0;
                    let (len, _, q) = browser.list_facts();
                    self.report.push(format!(
                        "{label}: list ready after {ms:.0} ms (core query {} ms), {len} rows; \
                         UI ticks while waiting: {}",
                        q.map_or("?".to_string(), |q| format!("{q:.0}")),
                        stats(&self.gaps),
                    ));
                    self.next();
                }
            }
            Step::Scroll(label, lines, ticks) => {
                let (lines, ticks) = (&lines, &ticks);
                if self.ticks_done == 0 {
                    self.gaps.clear();
                } else if let Some(g) = gap {
                    self.gaps.push(g);
                }
                if self.ticks_done >= *ticks {
                    let (len, top, _) = browser.list_facts();
                    let line = format!(
                        "{label}: {}; ended at row {top} of {len}",
                        stats(&self.gaps)
                    );
                    self.report.push(line);
                    self.next();
                } else {
                    browser.update(Message::Scrolled(ScrollDelta::Lines { x: 0.0, y: *lines }));
                    self.ticks_done += 1;
                }
            }
            Step::Jump(label, to_end) => {
                browser.update(Message::Slider(if to_end { usize::MAX } else { 0 }));
                let (len, top, _) = browser.list_facts();
                self.report.push(format!("{label}: top row {top} of {len}"));
                self.next();
            }
        }
        false
    }

    fn next(&mut self) {
        self.at += 1;
        self.ticks_done = 0;
    }

    fn finish(&mut self) {
        let text = self.report.join("\n") + "\n";
        // The demo never writes files (AGENTS.md write rules): the report goes to stderr.
        eprint!("{text}");
    }
}

/// `250 ticks, avg 16.7 ms, p95 17.4 ms, max 21.0 ms, over 33 ms: 0, over 100 ms: 0`.
fn stats(gaps: &[f64]) -> String {
    if gaps.is_empty() {
        return "no ticks".to_string();
    }
    let mut v = gaps.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    let p95 = v[(v.len() * 95 / 100).min(v.len() - 1)];
    let max = v[v.len() - 1];
    format!(
        "{} ticks, avg {avg:.1} ms, p95 {p95:.1} ms, max {max:.1} ms, over 33 ms: {}, over 100 ms: {}",
        v.len(),
        v.iter().filter(|&&g| g > 33.0).count(),
        v.iter().filter(|&&g| g > 100.0).count(),
    )
}
