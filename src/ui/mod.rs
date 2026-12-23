//! The Iced user interface (tasks F1 to F7).
//!
//! * `theme`: colours, fonts and widget styles, light and dark (AC-12.3).
//! * `start`: the start screen (F2).
//! * `health`: drive health on the start screen and the administrator restart (F14).
//! * `progress`: the progress screen (F3).
//! * `results`: the results browser (F4); `filter_bar`: search and size filter (F5).
//! * `dialogs`: the export dialog, the disconnected-drive alert and the "no longer there"
//!   message (F6). `compare`: the compare screen (F7).
//! * `demo`: a developer switch (`FOLDER_LOOKUP_DEMO`) that opens the results screen on fake data
//!   and can time scrolling and filtering. It is off unless the variable is set.
//!
//! The UI reaches the core through `folder_lookup::core::contract` and builds the real services
//! (task F8): `RealScanService` (scans and saved versions), `HistoryStore` (compare screen),
//! `CsvExport` (export), `core::drives` and `core::paths` (start screen), `core::open_location`
//! (show in file manager) and `core::settings` (what is remembered between runs: scan mode,
//! last size filter, last start path, window size and theme; AC-4.6, 7.5, 12.1, 12.2, 12.3).
//! Only the developer switch `FOLDER_LOOKUP_DEMO` uses the fake data source of `core::fake`; it
//! is off by default and then nothing fake is built and no setting is read or written.
//!
//! How the app runs: one `App` value holds the current screen. A running scan reports through
//! a channel. A 100 ms timer drains that channel and applies only the newest progress event,
//! so the screen never redraws for progress more than 10 times a second (AC-4.4).

pub mod compare;
pub mod demo;
pub mod dialogs;
pub mod filter_bar;
pub mod health;
pub mod progress;
pub mod results;
pub mod start;
pub mod theme;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use folder_lookup::core::contract::{
    CompareRequest, CompareResult, CoreError, DestinationCheck, DriveKind, ExportReport,
    ExportScope, HistoryService, ScanEvent, ScanHandle, ScanKind, ScanMode, ScanNotice,
    ScanRequest, ScanResult, ScanService, StartScreenState, VersionInfo, PROGRESS_INTERVAL,
};
use folder_lookup::core::drives;
use folder_lookup::core::export::CsvExport;
use folder_lookup::core::fake::{
    FakeExport, FakeHealthService, FakeHistory, FakeScanConfig, FakeScanService,
};
use folder_lookup::core::health::health_service;
use folder_lookup::core::history::HistoryStore;
use folder_lookup::core::paths::{check_start_path, CheckedPath, PathPolicy};
use folder_lookup::core::queue::RealScanService;
use folder_lookup::core::restart_state;
use folder_lookup::core::settings::{
    LoadStatus, SavedSizeFilter, Settings, ThemeChoice as SavedTheme,
};
use folder_lookup::platform;
use iced::theme::Mode;
use iced::widget::{button, column, container, row, text, Space};
use iced::{system, time, Element, Length, Subscription, Task, Theme};

use theme::{Btn, Fill, ThemeChoice, Tokens};

/// Which screen is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Start,
    Progress,
    Results,
    Compare,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// 100 ms timer: drains scan events and moves the animation.
    Tick(Instant),
    /// The system theme was read or changed.
    SystemTheme(Mode),
    SetTheme(ThemeChoice),
    Start(start::Message),
    Progress(progress::Message),
    Results(results::Message),
    Compare(compare::Message),
    Dialogs(dialogs::Message),
    /// The saved versions of a path were read (F7).
    Versions(PathBuf, Result<Vec<VersionInfo>, CoreError>),
    /// A comparison ended; the number says which request it answers (F7).
    Compared(u64, Result<CompareResult, CoreError>),
    /// The save picker of the export dialog closed.
    LocationPicked(Option<PathBuf>),
    /// A destination check of the export dialog ended; the number says which one (I5).
    DestinationChecked(u64, Result<DestinationCheck, CoreError>),
    /// The export ended.
    Exported(Result<ExportReport, CoreError>),
    /// Show in file manager was tried.
    Opened(dialogs::OpenRequest, dialogs::Opened),
    /// A key pressed while the results screen shows and no text box used it.
    Key(results::Key),
    /// Short timer while a query runs: reads the reply.
    Poll,
    /// Developer timer for the demo benchmark.
    BenchTick,
    /// The folder picker closed. `None` means the user cancelled.
    FolderPicked(Option<PathBuf>),
    /// Back to the start screen from the results screen.
    NewScan,
    /// The window changed size (logical pixels): remembered for the next start (AC-12.1).
    Resized(iced::Size),
    /// The user closed the window: settings are saved, then the app ends.
    CloseRequested,
    /// Short timer while a setting waits to be written.
    SaveTick,
    /// The restart as administrator was accepted or did not happen.
    Restarted(Result<(), CoreError>),
}

/// Everything the app remembers while it runs.
pub struct App {
    screen: Screen,
    theme_choice: ThemeChoice,
    system_mode: Mode,
    now: Instant,
    start: start::State,
    progress: progress::State,
    scans: Arc<dyn ScanService>,
    handle: Option<ScanHandle>,
    /// Finished items of the running scan, handed to `browser` when the queue ends.
    results: Vec<ScanResult>,
    browser: results::State,
    compare: compare::State,
    dialogs: dialogs::State,
    history: Arc<dyn HistoryService>,
    demo: Option<demo::Demo>,
    /// What is remembered between runs (AC-12.1). Not read or written in the demo.
    settings: Settings,
    /// A setting changed and is not on disk yet.
    settings_dirty: bool,
}

/// Saved versions when the history folder cannot be found: nothing to list.
struct NoHistory;

impl HistoryService for NoHistory {
    fn versions(&self, _path: &std::path::Path) -> Result<Vec<VersionInfo>, CoreError> {
        Ok(Vec::new())
    }
    fn compare(&self, _request: &CompareRequest) -> Result<CompareResult, CoreError> {
        Err(CoreError::NeedTwoVersions)
    }
}

/// The smallest window the layout is made for.
const MIN_WINDOW: iced::Size = iced::Size::new(980.0, 640.0);
const DEFAULT_WINDOW: iced::Size = iced::Size::new(1100.0, 740.0);

impl From<ThemeChoice> for SavedTheme {
    fn from(choice: ThemeChoice) -> Self {
        match choice {
            ThemeChoice::System => Self::System,
            ThemeChoice::Light => Self::Light,
            ThemeChoice::Dark => Self::Dark,
        }
    }
}

impl From<SavedTheme> for ThemeChoice {
    fn from(choice: SavedTheme) -> Self {
        match choice {
            SavedTheme::System => Self::System,
            SavedTheme::Light => Self::Light,
            SavedTheme::Dark => Self::Dark,
        }
    }
}

/// The size filter boxes as they look when nothing was typed (units as in the mockup).
fn default_filter() -> SavedSizeFilter {
    let (min_text, min_unit, max_text, max_unit) = filter_bar::State::new().saved();
    SavedSizeFilter {
        min_text,
        min_unit,
        max_text,
        max_unit,
    }
}

/// Reads the settings file. A missing or damaged file gives the defaults of the screens
/// (AC-12.2); `Settings::load` has already replaced a damaged file with a clean one.
fn load_settings() -> Settings {
    let (mut settings, status) = Settings::load();
    if matches!(status, LoadStatus::Missing | LoadStatus::Damaged) {
        settings.size_filter = default_filter();
    }
    settings
}

/// The window size to open with: the remembered one, never below the minimum.
fn start_size(settings: &Settings) -> iced::Size {
    settings.window_size.map_or(DEFAULT_WINDOW, |(w, h)| {
        iced::Size::new(
            (w as f32).max(MIN_WINDOW.width),
            (h as f32).max(MIN_WINDOW.height),
        )
    })
}

/// True when `FOLDER_LOOKUP_TRACE` is set: query times go to stderr.
pub fn trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FOLDER_LOOKUP_TRACE").is_some())
}

/// The window icon: logo A1, built into the program (AC-15.6, AC-15.9).
fn window_icon() -> Option<iced::window::Icon> {
    const PIXELS: &[u8] = include_bytes!("../../design/logo/export/window-64.rgba");
    iced::window::icon::from_rgba(PIXELS.to_vec(), 64, 64).ok()
}

/// Starts the app. `restart` is the start screen carried over a restart as administrator.
pub fn run(restart: Option<StartScreenState>) -> iced::Result {
    // The developer switch shows fake data and must not touch the user's settings.
    let demo_on = std::env::var_os("FOLDER_LOOKUP_DEMO").is_some();
    let mut settings = if demo_on {
        Settings::default()
    } else {
        load_settings()
    };
    if let Some(state) = &restart {
        settings.theme = state.theme;
        settings.window_size = state.window_size.or(settings.window_size);
    }
    let size = start_size(&settings);
    iced::application(
        move || {
            let (mut app, task) = App::new(settings.clone(), demo_on);
            let restored = match &restart {
                Some(state) => app.restore_restart(state),
                None => Task::none(),
            };
            (app, Task::batch([task, restored]))
        },
        App::update,
        App::view,
    )
    .title("Folder Lookup")
    .theme(App::theme)
    .subscription(App::subscription)
    .default_font(theme::BODY)
    .window(iced::window::Settings {
        size,
        min_size: Some(MIN_WINDOW),
        exit_on_close_request: false,
        icon: window_icon(),
        ..iced::window::Settings::default()
    })
    .centered()
    .run()
}

impl App {
    fn new(settings: Settings, demo_on: bool) -> (Self, Task<Message>) {
        let demo = if demo_on { demo::from_env() } else { None };
        let (scans, history, start): (Arc<dyn ScanService>, Arc<dyn HistoryService>, _) =
            if demo.is_some() {
                // Fake data: a scan takes a few seconds and ends with a large result.
                (
                    Arc::new(FakeScanService::new(FakeScanConfig {
                        entries: 600_000,
                        steps: 100,
                        step_delay: Duration::from_millis(60),
                        ..FakeScanConfig::default()
                    })),
                    Arc::new(FakeHistory),
                    {
                        let mut start = start::State::sample();
                        start.connect_health(Arc::new(FakeHealthService::default()), true, false);
                        start
                    },
                )
            } else {
                let history: Arc<dyn HistoryService> = match HistoryStore::for_platform() {
                    Some(store) => Arc::new(store),
                    None => Arc::new(NoHistory),
                };
                let mut start = start::State::new();
                start.restore(settings.scan_mode, settings.last_start_path.as_deref());
                let system = platform::current();
                start.connect_health(
                    Arc::new(health_service()),
                    system.can_elevate(),
                    system.is_elevated(),
                );
                (Arc::new(RealScanService::for_platform()), history, start)
            };
        let mut app = Self {
            screen: Screen::Start,
            theme_choice: settings.theme.into(),
            system_mode: Mode::None,
            now: Instant::now(),
            start,
            progress: progress::State::default(),
            scans,
            handle: None,
            results: Vec::new(),
            browser: results::State::new(Vec::new()),
            compare: compare::State::new(PathBuf::new(), ScanMode::Normal),
            dialogs: dialogs::State::new(),
            history,
            demo: None,
            settings,
            settings_dirty: false,
        };
        if let Some(d) = demo {
            app.theme_choice = d.theme;
            app.browser = d.open();
            app.screen = Screen::Results;
            app.show_demo(&d.show);
            app.demo = Some(d);
        }
        let mut tasks = vec![system::theme().map(Message::SystemTheme)];
        if !app.is_demo() {
            // Listing the drives can wait for a dead mapped drive: not on the UI thread (I5).
            tasks.push(Task::perform(off_thread(drives::list_drives), |r| {
                Message::Start(start::Message::DrivesListed(unexpected_stop(r)))
            }));
        }
        (app, Task::batch(tasks))
    }

    /// Fills the start screen after a restart as administrator and finds the start points
    /// this process cannot see (AC-14.20). Nothing is scanned.
    fn restore_restart(&mut self, state: &StartScreenState) -> Task<Message> {
        self.start
            .restore_restart(state, restart_state::uses_other_account(state));
        let starts = state.starts.clone();
        // A dead network path can take a long time to answer: not on the UI thread (I5).
        Task::perform(off_thread(move || unseen(starts)), |paths| {
            Message::Start(start::Message::Unseen(paths.unwrap_or_default()))
        })
    }

    /// True while the developer switch is on: fake data, and no settings are written.
    fn is_demo(&self) -> bool {
        self.demo.is_some()
    }

    /// Notes a changed setting; the short timer (or closing the window) writes it.
    fn remember(&mut self, change: impl FnOnce(&mut Settings)) {
        if self.is_demo() {
            return;
        }
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings != before {
            self.settings_dirty = true;
        }
    }

    /// Writes the settings file (a temporary file, then a rename: AC-12.2). A failure is only
    /// reported on stderr; the app works without remembering.
    fn save_settings(&mut self) {
        if !self.settings_dirty {
            return;
        }
        self.settings_dirty = false;
        if let Err(error) = self.settings.save() {
            eprintln!("{error}");
        }
    }

    /// The mode and the size filter on screen are remembered as they change (AC-4.6, AC-7.5).
    fn remember_screens(&mut self) {
        let mode = self.start.mode();
        let filter = self.browser.saved_filter();
        self.remember(|s| {
            s.scan_mode = mode;
            if let Some((min_text, min_unit, max_text, max_unit)) = filter {
                s.size_filter = SavedSizeFilter {
                    min_text,
                    min_unit,
                    max_text,
                    max_unit,
                };
            }
        });
    }

    /// The results screen for finished scans, with the remembered size filter put back (AC-7.5).
    fn open_results(&mut self, results: Vec<ScanResult>) {
        self.browser = results::State::new(results);
        if !self.is_demo() && self.settings.size_filter != default_filter() {
            let f = self.settings.size_filter.clone();
            self.browser
                .restore_filter(&f.min_text, f.min_unit, &f.max_text, f.max_unit);
        }
        self.screen = Screen::Results;
    }

    /// Opens the export dialog for the list on screen, on the real export (or the fake one in
    /// the demo).
    fn open_export(&mut self) {
        let Some(ctx) = self.browser.export_context() else {
            return;
        };
        let services = match self.browser.export_source() {
            Some((source, others)) if !self.is_demo() => real_export_services(source, others),
            _ => fake_export_services(&ctx),
        };
        self.dialogs.open_export(ctx, services);
    }

    /// Developer switch (`show=` in `FOLDER_LOOKUP_DEMO`): puts a dialog, the compare screen or an
    /// alert on screen at start, so each can be looked at without clicking.
    fn show_demo(&mut self, what: &str) {
        let Some(ctx) = self.browser.export_context() else {
            return;
        };
        let path = ctx.scan_path.clone();
        let outside = PathBuf::from("Z:\\Reports").join("out.csv");
        let export = |app: &mut Self| {
            app.dialogs
                .open_export(ctx.clone(), fake_export_services(&ctx));
        };
        match what {
            "export" => export(self),
            "export-refused" => {
                export(self);
                self.dialogs.location_chosen(Some(path.join("out.csv")));
            }
            "export-notice" => {
                export(self);
                self.dialogs.location_chosen(Some(path.join("out.csv")));
            }
            "export-done" | "export-failed" | "export-writing" => {
                export(self);
                self.dialogs.location_chosen(Some(outside));
                let _ = self.dialogs.update(dialogs::Message::Export);
                match what {
                    "export-done" => self.dialogs.export_finished(Ok(ExportReport {
                        path: PathBuf::from("Z:\\Reports").join("out.csv"),
                        rows: ctx.total_rows,
                    })),
                    "export-failed" => self
                        .dialogs
                        .export_finished(Err(CoreError::Io("Access is denied.".into()))),
                    _ => {}
                }
            }
            "compare" | "compare-one" | "compare-same" => {
                self.compare = compare::State::new(path.clone(), ScanMode::Normal);
                self.screen = Screen::Compare;
                let mut versions = self.history.versions(&path);
                if what == "compare-one" {
                    if let Ok(v) = &mut versions {
                        v.truncate(1);
                    }
                }
                if let compare::Action::Compare { request, token } =
                    self.compare.versions_loaded(&path, versions)
                {
                    let result = self.history.compare(&request);
                    let result = if what == "compare-same" {
                        result.map(|mut r| {
                            r.rows.clear();
                            r.total_delta = 0;
                            r
                        })
                    } else {
                        result
                    };
                    self.compare.compared(token, result);
                }
            }
            "missing" => {
                let request = dialogs::OpenRequest {
                    path: path.join("Downloads").join("printer-driver.zip"),
                    rescan: self.browser.active_scan(),
                };
                self.dialogs.opened(&request, dialogs::Opened::Missing);
            }
            "alert" => {
                let at = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_035_660);
                self.dialogs.alert_disconnected(PathBuf::from("E:\\"), at);
                self.dialogs.alert_disconnected(PathBuf::from("F:\\"), at);
            }
            _ => {}
        }
    }

    fn tokens(&self) -> Tokens {
        self.theme_choice.tokens(self.system_mode)
    }

    fn theme(&self) -> Theme {
        self.tokens().base_theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            system::theme_changes().map(Message::SystemTheme),
            iced::window::resize_events().map(|(_, size)| Message::Resized(size)),
            iced::window::close_requests().map(|_| Message::CloseRequested),
        ];
        if self.settings_dirty {
            subs.push(time::every(Duration::from_millis(500)).map(|_| Message::SaveTick));
        }
        if self.handle.is_some() || self.dialogs.is_busy() {
            subs.push(time::every(PROGRESS_INTERVAL).map(Message::Tick));
        }
        if self.start.health_reading() {
            subs.push(
                time::every(PROGRESS_INTERVAL)
                    .map(|_| Message::Start(start::Message::Health(health::Message::Poll))),
            );
        }
        if self.dialogs.is_open() {
            subs.push(iced::event::listen_with(escape_event));
        } else if self.screen == Screen::Start && self.start.details_open() {
            subs.push(iced::event::listen_with(close_details_event));
        }
        if self.screen == Screen::Results {
            subs.push(iced::event::listen_with(key_event));
            if self.browser.pending() {
                subs.push(time::every(Duration::from_millis(15)).map(|_| Message::Poll));
            }
            if self.demo.as_ref().is_some_and(demo::Demo::benchmarking) {
                subs.push(time::every(Duration::from_millis(16)).map(|_| Message::BenchTick));
            }
        }
        Subscription::batch(subs)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        // A dialog change may have asked for a destination check: it runs off the UI thread.
        match self.dialogs.take_check() {
            Some(request) => Task::batch([task, destination_check_task(request)]),
            None => task,
        }
    }

    /// What a start screen action needs from the app.
    fn start_action(&mut self, action: start::Action) -> Task<Message> {
        match action {
            start::Action::None => {}
            start::Action::PickFolder => {
                return Task::perform(pick_folder(), Message::FolderPicked);
            }
            start::Action::Begin(request) => self.begin_scan(request),
            start::Action::CheckPath {
                token,
                path,
                policy,
            } => return start_check_task(token, path, policy),
            // The demo never asks Windows for anything (review M6).
            start::Action::Elevate(_) if self.is_demo() => {
                self.start.restart_failed(&CoreError::InvalidInput(
                    "The demo does not restart the app.".into(),
                ));
            }
            start::Action::Elevate(mut state) => {
                state.theme = self.theme_choice.into();
                state.window_size = self.settings.window_size;
                // The new process reads the settings file.
                self.save_settings();
                return Task::perform(
                    off_thread(move || restart_state::restart_as_administrator(&state)),
                    |r| Message::Restarted(unexpected_stop(r)),
                );
            }
        }
        Task::none()
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick(now) => {
                self.now = now;
                self.drain_events();
            }
            Message::SystemTheme(mode) => self.system_mode = mode,
            Message::SetTheme(choice) => {
                self.theme_choice = choice;
                self.remember(|s| s.theme = choice.into());
            }
            Message::Resized(size) => {
                // Logical pixels, as Iced reports them; a tiny size while minimised is ignored.
                if size.width >= MIN_WINDOW.width && size.height >= MIN_WINDOW.height {
                    let wh = (size.width.round() as u32, size.height.round() as u32);
                    self.remember(|s| s.window_size = Some(wh));
                }
            }
            Message::SaveTick => self.save_settings(),
            Message::Restarted(result) => match result {
                // The new program has started: this window closes (AC-14.20).
                Ok(()) => {
                    self.save_settings();
                    return iced::exit();
                }
                Err(error) => self.start.restart_failed(&error),
            },
            Message::CloseRequested => {
                self.save_settings();
                return iced::exit();
            }
            Message::Start(msg) => {
                let action = self.start.update(msg);
                self.remember_screens();
                return self.start_action(action);
            }
            Message::FolderPicked(path) => {
                if let Some(path) = path {
                    let action = self.start.begin_check(path, false);
                    return self.start_action(action);
                }
            }
            Message::Progress(msg) => {
                if let Some(handle) = &self.handle {
                    match msg {
                        progress::Message::CancelThis => handle.cancel_this(),
                        progress::Message::CancelAll => handle.cancel_all(),
                    }
                    self.progress.stopping = true;
                }
            }
            Message::NewScan => {
                self.results.clear();
                self.browser = results::State::new(Vec::new());
                self.screen = Screen::Start;
            }
            Message::Results(msg) => {
                let action = self.browser.update(msg);
                self.remember_screens();
                if let Some(task) = self.results_action(action) {
                    return task;
                }
            }
            Message::Compare(msg) => match self.compare.update(msg) {
                compare::Action::None => {}
                compare::Action::Back => self.screen = Screen::Results,
                compare::Action::Scan { path, mode } => {
                    let request = self.start.request_for(path, ScanKind::Full, mode);
                    self.begin_scan(request);
                }
                compare::Action::Compare { request, token } => {
                    return self.run_compare(request, token);
                }
            },
            Message::Versions(path, versions) => {
                if let compare::Action::Compare { request, token } =
                    self.compare.versions_loaded(&path, versions)
                {
                    return self.run_compare(request, token);
                }
            }
            Message::Compared(token, result) => self.compare.compared(token, result),
            Message::Dialogs(msg) => match self.dialogs.update(msg) {
                dialogs::Action::None => {}
                dialogs::Action::PickLocation { dir, name } => {
                    return Task::perform(
                        dialogs::pick_location(dir, name),
                        Message::LocationPicked,
                    );
                }
                dialogs::Action::Export { service, request } => {
                    return Task::perform(off_thread(move || service.export(&request)), |r| {
                        Message::Exported(unexpected_stop(r))
                    });
                }
                dialogs::Action::ShowInFileManager(path) => {
                    return show_in_file_manager(dialogs::OpenRequest { path, rescan: None });
                }
                dialogs::Action::Rescan(r) => {
                    let request = self.start.request_for(r.path, r.kind, r.mode);
                    self.begin_scan(request);
                }
            },
            Message::LocationPicked(path) => self.dialogs.location_chosen(path),
            Message::DestinationChecked(token, result) => {
                self.dialogs.check_finished(token, result);
            }
            Message::Exported(result) => self.dialogs.export_finished(result),
            Message::Opened(request, outcome) => self.dialogs.opened(&request, outcome),
            Message::Key(key) => {
                // Arrow keys belong to the dialog while one is open (nothing moves behind it).
                if !self.dialogs.is_open() {
                    self.browser.key(key);
                }
            }
            Message::Poll => self.browser.poll(),
            Message::BenchTick => {
                // The time the message is handled, not the timer's scheduled time: a stalled
                // UI shows up as a long gap.
                let now = Instant::now();
                if let Some(d) = &mut self.demo {
                    if d.bench_tick(now, &mut self.browser) {
                        return iced::exit();
                    }
                }
            }
        }
        Task::none()
    }

    /// Runs what the results screen asked for. `Some(task)` when the app has background work.
    fn results_action(&mut self, action: results::Action) -> Option<Task<Message>> {
        match action {
            results::Action::None => {}
            results::Action::NewScan => return Some(self.update(Message::NewScan)),
            results::Action::Scan { path, kind, mode } => {
                let request = self.start.request_for(path, kind, mode);
                self.begin_scan(request);
            }
            results::Action::ShowInFileManager(path) => {
                let rescan = self.browser.active_scan();
                return Some(show_in_file_manager(dialogs::OpenRequest { path, rescan }));
            }
            results::Action::Export => self.open_export(),
            results::Action::Compare { path, mode } => {
                self.compare = compare::State::new(path.clone(), mode);
                self.screen = Screen::Compare;
                let history = Arc::clone(&self.history);
                let key = path.clone();
                return Some(Task::perform(
                    off_thread(move || history.versions(&key)),
                    move |r| Message::Versions(path.clone(), unexpected_stop(r)),
                ));
            }
        }
        None
    }

    /// Compares two saved versions off the UI thread (AC-10.3 reads the older one from disk).
    fn run_compare(&self, request: CompareRequest, token: u64) -> Task<Message> {
        let history = Arc::clone(&self.history);
        Task::perform(off_thread(move || history.compare(&request)), move |r| {
            Message::Compared(token, unexpected_stop(r))
        })
    }

    fn begin_scan(&mut self, mut request: ScanRequest) {
        // The result on screen stays in memory until this scan ends, so the 4 GB cap of the new
        // scan counts it (I4). From the start screen nothing is on screen and this is 0.
        request.options.held_bytes = self.browser.memory_bytes();
        let mode = request.options.mode;
        let kind = request.options.kind;
        let starts = request.starts.clone();
        match self.scans.start(request) {
            Ok(handle) => {
                // The last start path is remembered once a scan really starts (AC-12.1).
                if let Some(first) = starts.first().cloned() {
                    self.remember(|s| s.last_start_path = Some(first));
                }
                self.progress = progress::State::new(kind, mode, starts);
                self.handle = Some(handle);
                self.results.clear();
                self.screen = Screen::Progress;
            }
            Err(error) => self.start.set_error(error.to_string()),
        }
    }

    /// Reads every waiting scan event. Progress events are merged: only the newest counts,
    /// so a redraw for progress happens at most once per timer tick (100 ms).
    fn drain_events(&mut self) {
        let Some(handle) = &self.handle else { return };
        let mut finished = false;
        while let Ok(event) = handle.events.try_recv() {
            match event {
                ScanEvent::ItemStarted {
                    index, drive_kind, ..
                } => self.progress.item_started(index, drive_kind),
                ScanEvent::Progress(p) => self.progress.latest = Some(p),
                ScanEvent::Notice { notice, .. } => self.progress.add_notice(notice),
                // The alert stays on every screen until the user dismisses it (AC-11.2).
                ScanEvent::DriveDisconnected { drive, at, .. } => {
                    self.dialogs.alert_disconnected(drive, at);
                }
                ScanEvent::ItemFinished { index, result } => {
                    self.progress.item_finished(index, &result);
                    self.results.push(result);
                }
                ScanEvent::ItemFailed { index, error } => {
                    self.progress.item_failed(index, error);
                }
                ScanEvent::Finished { .. } => finished = true,
            }
        }
        if finished {
            self.handle = None;
            if self.results.is_empty() {
                // Nothing could run: say why on the start screen (AC-1.3).
                if let Some(why) = self.progress.first_failure() {
                    self.start.set_error(why);
                }
                // The old result cannot be reached from the start screen: free it.
                self.browser = results::State::new(Vec::new());
                self.screen = Screen::Start;
            } else {
                let results = std::mem::take(&mut self.results);
                self.open_results(results);
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let t = self.tokens();
        let body: Element<'_, Message> = match self.screen {
            Screen::Start => self
                .start
                .view(t, self.handle.is_some())
                .map(Message::Start),
            Screen::Progress => self.progress.view(t, self.now).map(Message::Progress),
            Screen::Results => self.browser.view(t).map(Message::Results),
            Screen::Compare => self.compare.view(t).map(Message::Compare),
        };
        let mut page = column![self.title_bar(t)];
        if let Some(alerts) = self.dialogs.alerts_view(t) {
            page = page.push(alerts.map(Message::Dialogs));
        }
        let mut page: Element<'_, Message> = page.push(body).into();
        if self.screen == Screen::Start {
            page = self.start.overlay(t, page, Message::Start);
        }
        self.dialogs.overlay(t, page, self.now, Message::Dialogs)
    }

    /// The dark bar on top: app name and the theme switch (AC-12.3).
    fn title_bar(&self, t: Tokens) -> Element<'_, Message> {
        let choices = ThemeChoice::ALL
            .iter()
            .fold(row![].spacing(0), |r, &choice| {
                let kind = if choice == self.theme_choice {
                    Btn::OnChromeSelected
                } else {
                    Btn::OnChrome
                };
                r.push(
                    button(text(choice.label()).size(13))
                        .padding([3, 10])
                        .style(theme::button_style(t, kind))
                        .on_press(Message::SetTheme(choice)),
                )
            });
        container(
            row![
                mark(t),
                text("Folder Lookup").font(theme::DISPLAY_BOLD).size(15),
                Space::new().width(Length::Fill),
                text("Theme").size(13),
                choices,
            ]
            .spacing(10)
            .align_y(iced::Alignment::Center),
        )
        .padding([8, 14])
        .width(Length::Fill)
        .style(theme::area(t, Fill::Chrome))
        .into()
    }
}

/// The logo in the header: the 20 px drawing of `design\logo\logo-small-20.svg`, made of its
/// rectangles so that no picture support is needed. The header is dark in both themes, so the
/// dark-background colours of the logo are used.
fn mark<'a>(t: Tokens) -> Element<'a, Message> {
    const FOLDER: iced::Color = iced::Color::from_rgb8(0x28, 0x91, 0xad);
    const BAR: iced::Color = iced::Color::from_rgb8(0xff, 0xcf, 0x66);
    let block = |w: u32, h: u32, color: iced::Color| {
        container(Space::new())
            .width(w)
            .height(h)
            .style(theme::rule(color))
    };
    // A strip of the folder body (x 1 to 19) with a shape from x 3 and the rest after it.
    let cut = move |w: u32, color: iced::Color| {
        row![
            block(2, 2, FOLDER),
            block(w, 2, color),
            block(16 - w, 2, FOLDER)
        ]
    };
    container(column![
        row![Space::new().width(1), block(7, 2, FOLDER)],
        row![Space::new().width(1), block(18, 2, FOLDER)],
        row![Space::new().width(1), cut(14, BAR)],
        row![Space::new().width(1), block(18, 2, FOLDER)],
        row![Space::new().width(1), cut(10, t.chrome)],
        row![Space::new().width(1), block(18, 2, FOLDER)],
        row![Space::new().width(1), cut(5, t.chrome)],
        row![Space::new().width(1), block(18, 2, FOLDER)],
    ])
    .width(20)
    .height(20)
    .padding(iced::Padding {
        top: 2.0,
        ..iced::Padding::ZERO
    })
    .into()
}

/// The start points that cannot be read by this process. Only metadata is asked for.
fn unseen(starts: Vec<PathBuf>) -> Vec<PathBuf> {
    starts
        .into_iter()
        .filter(|p| std::fs::metadata(p).is_err())
        .collect()
}

/// Closes the health details with Escape.
fn close_details_event(
    event: iced::Event,
    status: iced::event::Status,
    window: iced::window::Id,
) -> Option<Message> {
    escape_event(event, status, window)
        .map(|_| Message::Start(start::Message::Health(health::Message::Close)))
}

/// Maps key presses that no text box used to list navigation.
fn key_event(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    use iced::keyboard::{key::Named, Event, Key};
    if status == iced::event::Status::Captured {
        return None;
    }
    let iced::Event::Keyboard(Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    if modifiers.control() || modifiers.alt() || modifiers.logo() {
        return None;
    }
    let Key::Named(named) = key else { return None };
    Some(Message::Key(match named {
        Named::ArrowUp => results::Key::Up,
        Named::ArrowDown => results::Key::Down,
        Named::ArrowLeft => results::Key::Left,
        Named::ArrowRight => results::Key::Right,
        Named::PageUp => results::Key::PageUp,
        Named::PageDown => results::Key::PageDown,
        Named::Home => results::Key::Home,
        Named::End => results::Key::End,
        _ => return None,
    }))
}

/// Closes the open dialog with Escape (not while it is busy: the dialog ignores it then).
fn escape_event(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    use iced::keyboard::{key::Named, Event, Key};
    if status == iced::event::Status::Captured {
        return None;
    }
    match event {
        iced::Event::Keyboard(Event::KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) => Some(Message::Dialogs(dialogs::Message::Close)),
        _ => None,
    }
}

/// Checks a start path off the UI thread; a disconnected drive or a dead server can take a long
/// time to answer (I5). The answer carries the token of the request.
fn start_check_task(token: u64, path: PathBuf, policy: PathPolicy) -> Task<Message> {
    Task::perform(
        off_thread(move || -> Result<CheckedPath, CoreError> { check_start_path(&path, &policy) }),
        move |r| Message::Start(start::Message::Checked(token, unexpected_stop(r))),
    )
}

/// Checks an export destination off the UI thread (I5).
fn destination_check_task(request: dialogs::CheckRequest) -> Task<Message> {
    let token = request.token;
    Task::perform(
        off_thread(move || request.service.check_destination(&request.destination)),
        move |r| Message::DestinationChecked(token, unexpected_stop(r)),
    )
}

/// Runs `work` on its own thread. The future ends with `None` if the thread died.
pub fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Option<T>> {
    let (tx, rx) = iced::futures::channel::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
    });
    async move { rx.await.ok() }
}

/// A worker thread that died before it answered, as an error the screens can show.
fn unexpected_stop<T>(answer: Option<Result<T, CoreError>>) -> Result<T, CoreError> {
    answer.unwrap_or_else(|| Err(CoreError::Io("The work stopped unexpectedly.".to_string())))
}

/// Checks that the item still exists, then asks the platform to show it (AC-8.1, 8.3).
fn show_in_file_manager(request: dialogs::OpenRequest) -> Task<Message> {
    let path = request.path.clone();
    Task::perform(dialogs::open_off_thread(path), move |outcome| {
        Message::Opened(request.clone(), outcome)
    })
}

/// The real CSV export of one result (AC-9.1 to 9.5). It refuses a location inside the scanned
/// folder, and inside every other start point of the same queue (`others`: path, whole drive).
fn real_export_services(
    source: Arc<dyn folder_lookup::core::contract::ResultsSource>,
    others: Vec<(PathBuf, bool)>,
) -> dialogs::ServiceFor {
    Arc::new(move |_scope| {
        let mut export = CsvExport::new(Arc::clone(&source));
        for (path, whole_drive) in &others {
            export = export.with_scanned_root(path.clone(), *whole_drive);
        }
        Arc::new(export)
    })
}

/// Export services on fake data (developer switch only): it checks the destination against the scanned path
/// (AC-9.5) and reports success without writing anything.
fn fake_export_services(ctx: &dialogs::ExportContext) -> dialogs::ServiceFor {
    let roots = vec![ctx.scan_path.clone()];
    let whole_drive = ctx.whole_drive;
    let (visible, total) = (ctx.visible_rows, ctx.total_rows);
    Arc::new(move |scope| {
        Arc::new(FakeExport {
            scanned_roots: roots.clone(),
            whole_drive,
            rows: match scope {
                ExportScope::WhatISee => visible,
                ExportScope::WholeScan => total,
            },
        })
    })
}

/// Opens the native folder picker. It only chooses a path; nothing is read here.
async fn pick_folder() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a folder to measure")
        .pick_folder()
        .await
        .map(|h| h.path().to_path_buf())
}

// ---------------------------------------------------------------------------
// Shared helpers for the screens
// ---------------------------------------------------------------------------

/// `1234567` as `1,234,567`.
pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

/// Splits bytes into a figure and its binary unit (1 KB = 1024 B), like Windows Explorer.
fn scaled(bytes: u64) -> (f64, usize) {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    (value, unit)
}

/// Bytes as `1.50 GB`.
pub fn size(bytes: u64) -> String {
    let (value, unit) = scaled(bytes);
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Drive capacity: whole numbers below 1 TB (`512 GB`), two decimals above (`1.82 TB`).
pub fn capacity(bytes: u64) -> String {
    let (value, unit) = scaled(bytes);
    if unit >= 4 {
        format!("{value:.2} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// `83` seconds as `1:23`.
pub fn clock(elapsed: Duration) -> String {
    let s = elapsed.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// What to say about a drive kind on the start and progress screens.
pub fn kind_label(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Unknown => "Type unknown",
        other => other.label(),
    }
}

/// A short sentence for one notice, shown in a banner on the progress screen.
pub fn notice_text(notice: &ScanNotice) -> String {
    match notice {
        ScanNotice::NearNormalLimit { items, limit } => format!(
            "{} items found. Normal mode stops at {} and keeps what it has found. \
             Performance mode has no limit.",
            number(*items),
            number(*limit)
        ),
        ScanNotice::MemoryWarning { bytes } => format!(
            "This scan is using {} of memory. At 4 GB it stops and keeps what it has found. \
             Scanning a smaller folder needs less.",
            size(*bytes)
        ),
    }
}

/// The scan mode as a word.
pub fn mode_word(mode: ScanMode) -> &'static str {
    match mode {
        ScanMode::Normal => "normal",
        ScanMode::Performance => "performance",
    }
}

/// Text for a failed queue item.
pub fn failure_text(error: &CoreError) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_choice_round_trips_to_the_saved_one() {
        for choice in ThemeChoice::ALL {
            let saved: SavedTheme = choice.into();
            assert_eq!(ThemeChoice::from(saved), choice);
        }
        assert_eq!(SavedTheme::from(ThemeChoice::Dark), SavedTheme::Dark);
    }

    #[test]
    fn window_opens_at_the_saved_size_but_never_below_the_minimum() {
        let mut s = Settings::default();
        assert_eq!(start_size(&s), DEFAULT_WINDOW);
        s.window_size = Some((1400, 900));
        assert_eq!(start_size(&s), iced::Size::new(1400.0, 900.0));
        s.window_size = Some((400, 300));
        assert_eq!(start_size(&s), MIN_WINDOW);
    }

    #[test]
    fn the_default_filter_matches_the_boxes_on_screen() {
        let f = default_filter();
        assert!(f.min_text.is_empty() && f.max_text.is_empty());
        let (_, min_unit, _, max_unit) = filter_bar::State::new().saved();
        assert_eq!((f.min_unit, f.max_unit), (min_unit, max_unit));
        assert!(!f.filter().unwrap().is_active());
    }

    #[test]
    fn remembered_settings_are_restored_and_changes_are_noted_not_written() {
        let saved = Settings {
            theme: SavedTheme::Dark,
            scan_mode: ScanMode::Performance,
            ..Settings::default()
        };
        let (mut app, _) = App::new(saved, false);
        assert!(!app.is_demo());
        assert_eq!(app.theme_choice, ThemeChoice::Dark);
        assert_eq!(app.start.mode(), ScanMode::Performance);
        assert!(!app.settings_dirty);
        // A change marks the settings dirty; the write itself waits for the timer or the close.
        let _ = app.update(Message::SetTheme(ThemeChoice::Light));
        assert_eq!(app.settings.theme, SavedTheme::Light);
        assert!(app.settings_dirty);
        // The same value again changes nothing.
        app.settings_dirty = false;
        let _ = app.update(Message::SetTheme(ThemeChoice::Light));
        assert!(!app.settings_dirty);
        // A window size below the minimum (a minimised window) is not remembered.
        let _ = app.update(Message::Resized(iced::Size::new(160.0, 28.0)));
        assert_eq!(app.settings.window_size, None);
        let _ = app.update(Message::Resized(iced::Size::new(1280.4, 800.6)));
        assert_eq!(app.settings.window_size, Some((1280, 801)));
    }

    /// A demo to mark an app with. FOLDER_LOOKUP_DEMO is not set in the test run; the lock keeps
    /// two tests from changing it at once.
    fn some_demo() -> Option<demo::Demo> {
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _held = ENV
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var("FOLDER_LOOKUP_DEMO", "entries=10");
        let demo = demo::from_env();
        std::env::remove_var("FOLDER_LOOKUP_DEMO");
        demo
    }

    #[test]
    fn the_developer_switch_does_not_touch_settings() {
        // Nothing is written in the demo, and no setting is noted.
        let (mut app, _) = App::new(Settings::default(), true);
        app.demo = some_demo();
        assert!(app.is_demo());
        let _ = app.update(Message::SetTheme(ThemeChoice::Dark));
        assert!(!app.settings_dirty);
        assert_eq!(app.settings, Settings::default());
    }

    #[test]
    fn the_demo_never_asks_for_a_restart() {
        // Review M6: the refusal is immediate, so the button is not left waiting.
        let (mut app, _) = App::new(Settings::default(), true);
        app.demo = some_demo();
        app.screen = Screen::Start;
        let _ = app.update(Message::Start(start::Message::Health(
            health::Message::Elevate,
        )));
        assert_eq!(app.start.restart(), health::Restart::Failed);
    }

    #[test]
    fn memory_notice_names_the_real_figure() {
        let text = notice_text(&ScanNotice::MemoryWarning {
            bytes: 2 * (1 << 30) + (1 << 29),
        });
        assert!(text.contains("2.50 GB") && text.contains("4 GB"), "{text}");
        let near = notice_text(&ScanNotice::NearNormalLimit {
            items: 200_008,
            limit: 500_000,
        });
        assert!(
            near.contains("200,008") && near.contains("500,000"),
            "{near}"
        );
    }

    #[test]
    fn numbers_get_thousands_separators() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1_000), "1,000");
        assert_eq!(number(1_234_567), "1,234,567");
        assert_eq!(number(500_000), "500,000");
    }

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024), "1.00 KB");
        assert_eq!(size(1536), "1.50 KB");
        assert_eq!(size(3 * (1 << 30)), "3.00 GB");
    }

    #[test]
    fn capacity_drops_empty_decimals() {
        assert_eq!(capacity(512 * (1 << 30)), "512 GB");
        assert_eq!(capacity(1 << 40), "1.00 TB");
    }

    #[test]
    fn clock_pads_seconds() {
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
    }

    /// A scan service that records the request it was given and then refuses it.
    struct Recorder(std::sync::Mutex<Vec<ScanRequest>>);

    impl ScanService for Recorder {
        fn start(&self, request: ScanRequest) -> Result<ScanHandle, CoreError> {
            self.0.lock().unwrap().push(request);
            Err(CoreError::InvalidInput("recorded".into()))
        }
    }

    fn fake_result(entries: usize) -> ScanResult {
        use folder_lookup::core::contract::ResultsSource;
        use folder_lookup::core::fake::{FakeOptions, FakeTree};
        let tree = FakeTree::generate(&FakeOptions {
            entries,
            ..FakeOptions::default()
        });
        ScanResult {
            summary: tree.summary(),
            source: Arc::new(tree),
        }
    }

    fn request() -> ScanRequest {
        ScanRequest {
            starts: vec![PathBuf::from("scanned")],
            options: folder_lookup::core::contract::ScanOptions::new(
                ScanKind::Full,
                ScanMode::Normal,
            ),
        }
    }

    #[test]
    fn a_new_scan_counts_the_result_on_screen_against_the_memory_cap() {
        let (mut app, _) = App::new(Settings::default(), false);
        let recorder = Arc::new(Recorder(Default::default()));
        app.scans = recorder.clone();
        // From the start screen nothing is on screen.
        app.begin_scan(request());
        // A result is on screen (a rescan from the results screen).
        app.browser = results::State::new(vec![fake_result(500)]);
        let on_screen = app.browser.memory_bytes();
        assert!(on_screen > 0);
        app.begin_scan(request());
        // "New scan" empties the screen first: the next scan holds nothing.
        let _ = app.update(Message::NewScan);
        app.begin_scan(request());
        let held: Vec<u64> = recorder
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.options.held_bytes)
            .collect();
        assert_eq!(held, vec![0, on_screen, 0]);
    }

    #[test]
    fn the_old_result_is_freed_when_a_scan_ends_with_nothing() {
        let (mut app, _) = App::new(Settings::default(), false);
        app.browser = results::State::new(vec![fake_result(100)]);
        assert!(app.browser.memory_bytes() > 0);
        app.screen = Screen::Progress;
        let (tx, rx) = std::sync::mpsc::channel();
        let control = Arc::new(folder_lookup::core::contract::ScanControl::default());
        app.handle = Some(ScanHandle {
            events: rx,
            control,
        });
        tx.send(ScanEvent::Finished {
            cancelled_all: false,
        })
        .unwrap();
        app.drain_events();
        assert_eq!(app.screen, Screen::Start);
        assert_eq!(app.browser.memory_bytes(), 0);
    }

    #[test]
    fn the_window_icon_and_unseen_start_points() {
        // AC-15.6, 15.9: the icon is built into the program.
        assert!(window_icon().is_some());
        // AC-14.20: only start points that cannot be read are reported.
        let gone = std::env::temp_dir().join("folder-lookup-unseen-9b2d");
        assert_eq!(unseen(vec![std::env::temp_dir(), gone.clone()]), vec![gone]);
    }

    #[test]
    fn the_drive_list_is_read_after_start_and_not_in_the_demo() {
        let (mut app, _) = App::new(Settings::default(), false);
        let _ = app.update(Message::Start(start::Message::DrivesListed(Ok(Vec::new()))));
        assert!(!app.start.is_busy());
    }
}
