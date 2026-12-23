//! The start screen (task F2): drive cards, folder picker and pasted path, the scan queue,
//! scan type, scan mode and "include cloud folders". Covers AC-1.1 to 1.4, 4.1, 4.6 (the
//! mode toggle; the app remembers it), 5.4 and 5.5.
//!
//! Drives come from `core::drives` and a typed or picked path goes through
//! `core::paths::check_start_path`. Only the developer switch (`FOLDER_LOOKUP_DEMO`) uses the
//! fixed sample drives.

use std::path::{Path, PathBuf};

use folder_lookup::core::contract::{
    CoreError, DriveInfo, DriveKind, HealthService, ScanKind, ScanMode, ScanOptions, ScanRequest,
    StartScreenState,
};
use folder_lookup::core::drives;
use folder_lookup::core::paths::{CheckedPath, PathPolicy};
use folder_lookup::platform;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, checkbox, column, container, progress_bar, radio, row, scrollable, text, text_input,
    Space,
};
use iced::{Alignment, Element, Length};

use super::health::{self, Restart};
use super::theme::{self, Btn, Fill, Tokens, Tone};
use super::{capacity, kind_label};

#[derive(Debug, Clone)]
pub enum Message {
    /// A drive card was clicked: add the drive to the queue, or take it out again.
    ToggleDrive(PathBuf),
    /// The path box changed.
    PathInput(String),
    /// "Add" (or Enter in the path box).
    AddTyped,
    /// "Choose folder".
    Browse,
    /// Remove queue item `n`.
    Remove(usize),
    SetKind(ScanKind),
    SetMode(ScanMode),
    IncludeCloud(bool),
    /// "Start scan".
    StartScan,
    /// The drive list was read off the UI thread.
    DrivesListed(Result<Vec<DriveInfo>, CoreError>),
    /// A path check ended. The number says which check it answers; an older one is dropped.
    Checked(u64, Result<CheckedPath, CoreError>),
    /// Drive health: readings, details view and the administrator button.
    Health(health::Message),
    /// Start points that this process cannot see, after a restart (AC-14.20).
    Unseen(Vec<PathBuf>),
}

/// What the app should do after a start screen message.
#[derive(Debug)]
pub enum Action {
    None,
    PickFolder,
    Begin(ScanRequest),
    /// Check this path off the UI thread, then send `Message::Checked(token, ..)` (I5).
    CheckPath {
        token: u64,
        path: PathBuf,
        policy: PathPolicy,
    },
    /// Restart as administrator with this start screen. The app fills in theme and window.
    Elevate(StartScreenState),
}

/// A path check that was sent and has not answered yet.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Checking {
    token: u64,
    path: PathBuf,
    /// True when the path came from the text box (typing then cancels the check).
    typed: bool,
}

pub struct State {
    drives: Vec<DriveInfo>,
    /// Why the drive list is empty, when the platform could not list drives.
    drives_error: Option<String>,
    policy: PathPolicy,
    queue: Vec<PathBuf>,
    input: String,
    error: Option<String>,
    kind: ScanKind,
    mode: ScanMode,
    include_cloud: bool,
    /// True until the drive list has been read (it is read off the UI thread, I5).
    drives_loading: bool,
    checking: Option<Checking>,
    next_check: u64,
    health: health::State,
    /// Start points this process cannot see; they stay listed with a message (AC-14.20).
    unseen: Vec<PathBuf>,
    /// A message above the screen, after a restart under another account.
    notice: Option<String>,
}

impl State {
    /// The path rules of this computer. The drive list (AC-1.1) is empty until the app has read
    /// it off the UI thread and sent `Message::DrivesListed`.
    pub fn new() -> Self {
        let mut state = Self::with_drives(Vec::new(), None);
        state.drives_loading = true;
        state
    }

    /// The sample drives of the developer switch; no real drive is asked.
    pub fn sample() -> Self {
        Self::with_drives(sample_drives(), None)
    }

    fn with_drives(drives: Vec<DriveInfo>, drives_error: Option<String>) -> Self {
        Self {
            drives,
            drives_error,
            policy: PathPolicy::from_platform(),
            queue: Vec::new(),
            input: String::new(),
            error: None,
            kind: ScanKind::Full,
            mode: ScanMode::default(),
            include_cloud: false,
            drives_loading: false,
            checking: None,
            next_check: 0,
            health: health::State::default(),
            unseen: Vec::new(),
            notice: None,
        }
    }

    /// True while the drive list or a path check is pending.
    #[cfg(test)]
    pub(super) fn is_busy(&self) -> bool {
        self.drives_loading || self.checking.is_some()
    }

    /// Puts back what was remembered: the scan mode (AC-4.6) and the last start path, which
    /// goes into the path box (AC-12.1). Nothing is queued or checked until the user adds it.
    pub fn restore(&mut self, mode: ScanMode, last_path: Option<&Path>) {
        self.mode = mode;
        if let Some(path) = last_path {
            self.input = path.display().to_string();
        }
    }

    /// Gives the screen its health reader; the drives are read as soon as they are listed.
    pub fn connect_health(
        &mut self,
        service: std::sync::Arc<dyn HealthService>,
        can_elevate: bool,
        elevated: bool,
    ) {
        self.health.connect(service, can_elevate, elevated);
        self.health.read(&self.drives);
    }

    #[cfg(test)]
    pub fn restart(&self) -> Restart {
        self.health.restart()
    }

    pub fn health_reading(&self) -> bool {
        self.health.is_reading()
    }

    pub fn details_open(&self) -> bool {
        self.health.details_open()
    }

    /// Puts back the screen that was carried over a restart as administrator (AC-14.20).
    /// It only fills the screen: no scan starts.
    pub fn restore_restart(&mut self, state: &StartScreenState, other_account: bool) {
        self.queue = state.starts.clone();
        self.input = state.typed_path.clone();
        self.kind = state.kind;
        self.mode = state.mode;
        self.include_cloud = state.include_cloud;
        self.notice = other_account.then(|| {
            "You signed in with another account. It has its own settings and scan history."
                .to_string()
        });
    }

    /// The restart did not happen; the screen stays as it is (AC-14.19).
    pub fn restart_failed(&mut self, error: &CoreError) {
        self.health.restart_failed(error);
    }

    pub fn mode(&self) -> ScanMode {
        self.mode
    }

    /// A request to scan one path again (rescan, "Run full scan", "Rescan in performance mode"),
    /// with the platform's system and cloud roots filled in, like a request from this screen.
    pub fn request_for(&self, path: PathBuf, kind: ScanKind, mode: ScanMode) -> ScanRequest {
        let platform = platform::current();
        let mut options = ScanOptions::new(kind, mode);
        options.include_cloud = self.include_cloud;
        options.system_root = platform.system_root();
        options.cloud_roots = platform.cloud_roots();
        ScanRequest {
            starts: vec![path],
            options,
        }
    }

    pub fn set_error(&mut self, message: String) {
        self.error = Some(message);
    }

    /// Asks for a folder to be checked before it joins the queue (AC-1.2, AC-1.3, AC-5.4). The
    /// check runs off the UI thread (a slow or disconnected path must not freeze the window); the
    /// newest request wins and an older answer is dropped. `typed` is true for the text box.
    pub fn begin_check(&mut self, path: PathBuf, typed: bool) -> Action {
        self.next_check += 1;
        let token = self.next_check;
        self.checking = Some(Checking {
            token,
            path: path.clone(),
            typed,
        });
        self.error = None;
        Action::CheckPath {
            token,
            path,
            policy: self.policy.clone(),
        }
    }

    /// Takes the answer of a path check. A bad path shows a message and leaves the queue alone.
    /// The queue keeps the cleaned path of the core check.
    fn finish_check(&mut self, token: u64, result: Result<CheckedPath, CoreError>) {
        let Some(checking) = self.checking.take_if(|c| c.token == token) else {
            return; // stale: a newer check replaced it, or the text was edited
        };
        match result {
            Ok(checked) => {
                if !self.queue.contains(&checked.path) {
                    self.queue.push(checked.path);
                }
                if checking.typed || self.input.is_empty() {
                    self.input.clear();
                }
                self.error = None;
            }
            Err(error) => {
                self.input = checking.path.display().to_string();
                self.error = Some(error_text(&error));
            }
        }
    }

    /// A scan needs a folder or drive, and no Windows prompt open: accepting it closes this
    /// window, which would lose the scan (review M2).
    fn can_start(&self) -> bool {
        !self.queue.is_empty() && self.health.restart() != Restart::Waiting
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::ToggleDrive(root) => {
                if let Some(at) = self.queue.iter().position(|p| *p == root) {
                    self.queue.remove(at);
                } else {
                    self.queue.push(root);
                }
                self.error = None;
            }
            Message::PathInput(text) => {
                self.input = text;
                self.error = None;
                // Typing again drops the answer of a check of the old text.
                if self.checking.as_ref().is_some_and(|c| c.typed) {
                    self.checking = None;
                }
            }
            Message::AddTyped => {
                let typed = self.input.trim();
                if !typed.is_empty() {
                    return self.begin_check(PathBuf::from(typed), true);
                }
            }
            Message::DrivesListed(result) => {
                self.drives_loading = false;
                match result {
                    Ok(list) => {
                        self.drives = list;
                        self.drives_error = None;
                        self.health.read(&self.drives);
                    }
                    Err(e) => {
                        self.drives = Vec::new();
                        self.drives_error = Some(e.to_string());
                    }
                }
            }
            Message::Checked(token, result) => self.finish_check(token, result),
            Message::Unseen(paths) => self.unseen = paths,
            Message::Health(message) => match message {
                health::Message::Poll => self.health.poll(),
                health::Message::Refresh => self.health.read(&self.drives),
                health::Message::Open(root) => self.health.open(root),
                health::Message::Close => self.health.close(),
                health::Message::Elevate => {
                    // One prompt at a time.
                    if self.health.restart() != Restart::Waiting {
                        self.health.set_restart(Restart::Waiting);
                        return Action::Elevate(self.restart_state());
                    }
                }
            },
            Message::Browse => return Action::PickFolder,
            Message::Remove(at) => {
                if at < self.queue.len() {
                    self.queue.remove(at);
                }
            }
            Message::SetKind(kind) => self.kind = kind,
            Message::SetMode(mode) => self.mode = mode,
            Message::IncludeCloud(on) => self.include_cloud = on,
            Message::StartScan => {
                if !self.can_start() {
                    return Action::None;
                }
                let platform = platform::current();
                let mut options = ScanOptions::new(self.kind, self.mode);
                options.include_cloud = self.include_cloud;
                options.system_root = platform.system_root();
                options.cloud_roots = platform.cloud_roots();
                return Action::Begin(ScanRequest {
                    starts: self.queue.clone(),
                    options,
                });
            }
        }
        Action::None
    }

    fn restart_state(&self) -> StartScreenState {
        StartScreenState {
            starts: self.queue.clone(),
            typed_path: self.input.clone(),
            kind: self.kind,
            mode: self.mode,
            include_cloud: self.include_cloud,
            theme: Default::default(),
            window_size: None,
            previous_data_dir: None,
        }
    }

    /// Kind of drive that holds `path` (AC-4.1).
    fn kind_of(&self, path: &Path) -> DriveKind {
        drives::kind_of_path(path, &self.drives)
    }

    /// `scanning` turns the administrator button off (AC-14.15).
    pub fn view(&self, t: Tokens, scanning: bool) -> Element<'_, Message> {
        let left = scrollable(self.pick_column(t, scanning)).width(Length::Fill);
        let right = container(self.plan_column(t))
            .width(348)
            .height(Length::Fill)
            .style(|_| container::Style::default());
        let divider = container(Space::new())
            .width(1)
            .height(Length::Fill)
            .style(theme::rule(t.line));
        container(row![
            container(left).width(Length::Fill).height(Length::Fill),
            divider,
            container(right)
                .style(theme::area(t, Fill::Surface))
                .height(Length::Fill),
        ])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::area(t, Fill::Ground))
        .into()
    }

    /// The health details view over the whole window, when one is open.
    pub fn overlay<'a, M: 'a>(
        &'a self,
        t: Tokens,
        base: Element<'a, M>,
        wrap: impl Fn(Message) -> M + 'a,
    ) -> Element<'a, M> {
        self.health
            .overlay(t, base, &self.drives, move |m| wrap(Message::Health(m)))
    }

    // ----- left column: drives and folder -----

    fn pick_column(&self, t: Tokens, scanning: bool) -> Element<'_, Message> {
        let mut cards = column![self.health.heading(t).map(Message::Health)].spacing(10);
        for line in self.drives.chunks(3) {
            let mut r = row![].spacing(10);
            for drive in line {
                r = r.push(self.drive_card(t, drive));
            }
            // Keep the last row's cards the same width as the others.
            for _ in line.len()..3 {
                r = r.push(Space::new().width(Length::FillPortion(1)));
            }
            cards = cards.push(r);
        }

        if self.drives_loading {
            cards = cards.push(text("Looking for drives...").size(14).color(t.ink_2));
        }
        if let Some(why) = &self.drives_error {
            cards = cards.push(
                text(format!(
                    "The drives could not be listed ({why}). Paste a path or choose a folder."
                ))
                .size(14)
                .color(t.ink_2),
            );
        }

        if let Some(offer) = self.health.offer(t, &self.drives, scanning) {
            cards = cards.push(offer.map(Message::Health));
        }

        let bad = self.error.is_some();
        let field = text_input("Paste a path, for example D:\\Projects", &self.input)
            .on_input(Message::PathInput)
            .on_submit(Message::AddTyped)
            .padding([6, 10])
            .style(theme::input_style(t, bad));
        let path_row = row![
            field,
            button(text(if self.checking.is_some() {
                "Checking..."
            } else {
                "Add"
            }))
            .padding([6, 13])
            .style(theme::button_style(t, Btn::Normal))
            .on_press(Message::AddTyped),
            button(text("Choose folder"))
                .padding([6, 13])
                .style(theme::button_style(t, Btn::Normal))
                .on_press(Message::Browse),
        ]
        .spacing(8);

        let mut folder = column![
            text("Or scan one folder")
                .font(theme::DISPLAY_BOLD)
                .size(16),
            path_row,
        ]
        .spacing(7);
        if let Some(checking) = &self.checking {
            folder = folder.push(
                text(format!("Checking {}...", checking.path.display()))
                    .size(14)
                    .color(t.ink_2),
            );
        }
        if let Some(message) = &self.error {
            folder = folder.push(
                text(format!("\u{26A0} {message}"))
                    .size(14)
                    .color(t.tone(Tone::Bad).ink),
            );
        }

        let mut top = column![].spacing(20);
        if let Some(notice) = &self.notice {
            top = top.push(
                container(text(notice.as_str()).size(13.5))
                    .padding([9, 12])
                    .width(Length::Fill)
                    .style(theme::toned(t, Tone::Note, 4.0)),
            );
        }

        container(
            top.push(
                column![
                    column![
                    text("What do you want to measure?")
                        .font(theme::DISPLAY_BOLD)
                        .size(24),
                    text("Folder Lookup only reads. It never changes, moves or opens your files.")
                        .color(t.ink_2),
                ]
                    .spacing(4),
                    cards,
                    folder,
                ]
                .spacing(20),
            ),
        )
        .padding([22, 24])
        .width(Length::Fill)
        .into()
    }

    fn drive_card<'a>(&'a self, t: Tokens, drive: &'a DriveInfo) -> Element<'a, Message> {
        let position = self.queue.iter().position(|p| *p == drive.root);
        let used = drive.total_bytes.saturating_sub(drive.free_bytes);
        let used_share = if drive.total_bytes == 0 {
            0.0
        } else {
            used as f32 / drive.total_bytes as f32
        };
        let tone = if drive.kind == DriveKind::Unknown {
            Tone::Note
        } else {
            Tone::Plain
        };
        let top = row![
            text(drive_title(&drive.root))
                .font(theme::DISPLAY_BOLD)
                .size(20),
            text(drive.label.clone().unwrap_or_default())
                .size(14)
                .wrapping(Wrapping::None)
                .width(Length::Fill),
            badge(t, kind_label(drive.kind), tone),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let ruler = progress_bar(0.0..=1.0, used_share)
            .length(Length::Fill)
            .girth(8)
            .style(theme::ruler_style(t));
        let foot = row![
            text(format!(
                "{} free of {}",
                capacity(drive.free_bytes),
                capacity(drive.total_bytes)
            ))
            .size(12.5),
            Space::new().width(Length::Fill),
            text(position.map_or(String::new(), |p| format!("Scan {}", p + 1)))
                .size(12.5)
                .color(t.ink_2),
        ];
        // The remaining life sits directly under the size, only when the wear is known.
        let mut size = column![foot].spacing(2);
        if let Some(life) = self.health.life_line(drive) {
            size = size.push(text(life).size(12.5));
        }
        // Two separate controls: the upper part selects the drive, "Health details" below it
        // opens the reading. Neither is inside the other.
        let selected = position.is_some();
        let select = button(column![top, ruler, size].spacing(11))
            .padding([12, 13])
            .width(Length::Fill)
            .style(theme::card_select_style(t))
            .on_press(Message::ToggleDrive(drive.root.clone()));
        let line = container(Space::new())
            .width(Length::Fill)
            .height(1)
            .style(theme::rule(t.line));
        let health = self
            .health
            .card_part(t, drive, &self.drives)
            .map(Message::Health);
        container(column![
            select,
            container(column![line, health].spacing(8)).padding(iced::Padding {
                top: 0.0,
                right: 13.0,
                bottom: 10.0,
                left: 13.0,
            }),
        ])
        .padding(2)
        .width(Length::FillPortion(1))
        .style(theme::drive_card_frame(t, selected))
        .into()
    }

    // ----- right column: queue, options and the start button -----

    fn plan_column(&self, t: Tokens) -> Element<'_, Message> {
        let queue: Element<'_, Message> = if self.queue.is_empty() {
            text("Nothing here yet. Click a drive or add a folder.")
                .color(t.ink_2)
                .into()
        } else {
            let mut list = column![].spacing(0);
            for (i, path) in self.queue.iter().enumerate() {
                list = list.push(
                    container(
                        row![
                            text((i + 1).to_string()).size(13).color(t.ink_3).width(16),
                            text(path.display().to_string())
                                .wrapping(Wrapping::None)
                                .width(Length::Fill),
                            text(kind_label(self.kind_of(path)))
                                .size(12.5)
                                .color(t.ink_2),
                            button(text("\u{00D7}").size(16))
                                .padding([0, 8])
                                .style(theme::button_style(t, Btn::Quiet))
                                .on_press(Message::Remove(i)),
                        ]
                        .spacing(9)
                        .align_y(Alignment::Center),
                    )
                    .padding([6, 0])
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        border: iced::Border {
                            color: t.line,
                            width: 0.0,
                            radius: 0.0.into(),
                        },
                        ..container::Style::default()
                    }),
                );
                if self.unseen.contains(path) {
                    list = list.push(
                        text(
                            "\u{26A0} This window cannot see it with administrator rights, so it \
                             cannot be scanned here.",
                        )
                        .size(12.5)
                        .color(t.tone(Tone::Bad).ink),
                    );
                }
            }
            list.into()
        };

        let slow = self.slow_drive_note();
        let body = column![
            column![section_title("Scan order"), queue].spacing(8),
            column![
                section_title("Scan type"),
                option(
                    t,
                    "Quick",
                    "Approximate sizes, no item limit.",
                    ScanKind::Quick,
                    self.kind,
                    Message::SetKind,
                ),
                option(
                    t,
                    "Full",
                    "Exact sizes, with hard links counted once.",
                    ScanKind::Full,
                    self.kind,
                    Message::SetKind,
                ),
            ]
            .spacing(6),
            column![
                section_title("Scan mode"),
                option(
                    t,
                    "Normal",
                    "Stays in the background while you work. Each full scan stops at 500,000 \
                     files and folders. A quick scan has no limit.",
                    ScanMode::Normal,
                    self.mode,
                    Message::SetMode,
                ),
                option(
                    t,
                    "Performance",
                    "As fast as the drive allows, with no file limit.",
                    ScanMode::Performance,
                    self.mode,
                    Message::SetMode,
                ),
                text(slow).size(12.5).color(t.ink_2),
            ]
            .spacing(6),
            column![
                checkbox(self.include_cloud)
                    .label("Include cloud folders")
                    .on_toggle(Message::IncludeCloud)
                    .style(theme::checkbox_style(t)),
                text("OneDrive and Google Drive. Nothing is downloaded.")
                    .size(12.5)
                    .color(t.ink_2),
            ]
            .spacing(2),
        ]
        .spacing(20);

        let label = match self.kind {
            ScanKind::Quick => "Start quick scan",
            ScanKind::Full => "Start full scan",
        };
        let start = button(
            text(label)
                .size(15)
                .font(theme::BODY_BOLD)
                .width(Length::Fill)
                .align_x(Alignment::Center),
        )
        .padding([11, 13])
        .width(Length::Fill)
        .style(theme::button_style(t, Btn::Main))
        .on_press_maybe(self.can_start().then_some(Message::StartScan));

        column![
            scrollable(container(body).padding([22, 20])).height(Length::Fill),
            container(start)
                .padding([14, 20])
                .width(Length::Fill)
                .style(move |_| container::Style {
                    border: iced::Border {
                        color: t.line,
                        width: 1.0,
                        radius: 0.0.into(),
                    },
                    ..container::Style::default()
                }),
        ]
        .into()
    }

    /// AC-4.1: say before the scan when a queued drive is slower or of unknown type.
    fn slow_drive_note(&self) -> String {
        if self.mode != ScanMode::Performance {
            return String::new();
        }
        self.queue
            .iter()
            .filter_map(|p| match self.kind_of(p) {
                DriveKind::Hdd => Some(format!(
                    "{} is a hard disk, so it takes longer.",
                    p.display()
                )),
                DriveKind::Unknown => Some(format!(
                    "{} is read like a hard disk, because its type is unknown.",
                    p.display()
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn section_title<'a>(label: &'a str) -> iced::widget::Text<'a> {
    text(label).font(theme::DISPLAY_BOLD).size(16)
}

/// A radio choice with its explanation underneath.
fn option<'a, V: Copy + Eq + 'a>(
    t: Tokens,
    title: &'a str,
    detail: &'a str,
    value: V,
    selected: V,
    on_pick: impl Fn(V) -> Message + 'a,
) -> Element<'a, Message> {
    column![
        radio(title, value, Some(selected), on_pick)
            .style(theme::radio_style(t))
            .size(16),
        container(text(detail).size(12.5).color(t.ink_2))
            .padding([0, 0])
            .padding(iced::Padding {
                left: 25.0,
                ..iced::Padding::ZERO
            }),
    ]
    .spacing(2)
    .into()
}

/// A small tagged label; always carries text, never colour alone.
pub fn badge<'a, M: 'a>(t: Tokens, label: &'a str, tone: Tone) -> Element<'a, M> {
    container(text(label).size(12).wrapping(Wrapping::None))
        .padding([1, 7])
        .style(theme::toned(t, tone, 3.0))
        .into()
}

/// `C:` for `C:\`; the whole path where there is no drive letter.
fn drive_title(root: &Path) -> String {
    let full = root.display().to_string();
    let trimmed = full.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        full
    } else {
        trimmed.to_string()
    }
}

fn error_text(error: &CoreError) -> String {
    match error {
        CoreError::PathNotFound(_) => {
            "This folder does not exist. Check the spelling, or choose it with the folder picker."
                .to_string()
        }
        CoreError::NotReadable(_) => {
            "You do not have permission to read this folder, so no scan was started.".to_string()
        }
        CoreError::SystemFolderRefused(_) => "This is a protected system folder. Folder Lookup \
             never scans it, so no scan was started. Choose another folder."
            .to_string(),
        other => other.to_string(),
    }
}

/// Sample drives for the developer switch (`FOLDER_LOOKUP_DEMO`) only.
fn sample_drives() -> Vec<DriveInfo> {
    const GB: u64 = 1 << 30;
    let drive = |root: &str, label: &str, kind, total: u64, free: u64| DriveInfo {
        root: PathBuf::from(root),
        label: Some(label.to_string()),
        kind,
        total_bytes: total * GB,
        free_bytes: free * GB,
    };
    vec![
        drive("C:\\", "System", DriveKind::Ssd, 954, 412),
        drive("D:\\", "Data", DriveKind::Ssd, 1862, 903),
        drive("E:\\", "Backup", DriveKind::Hdd, 3725, 1190),
        drive("F:\\", "USB drive", DriveKind::Removable, 119, 88),
        drive("N:\\", "Render share", DriveKind::Network, 8192, 2410),
        drive("G:\\", "Drive", DriveKind::Unknown, 466, 301),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_lookup::core::paths::check_start_path;

    /// Runs the check that the app would run off the UI thread, and delivers its answer.
    fn answer(s: &mut State, action: Action) {
        let Action::CheckPath {
            token,
            path,
            policy,
        } = action
        else {
            panic!("expected a path check, got {action:?}");
        };
        let result = check_start_path(&path, &policy);
        s.update(Message::Checked(token, result));
    }

    fn add_now(s: &mut State, path: PathBuf) {
        let action = s.begin_check(path, false);
        answer(s, action);
    }

    #[test]
    fn windows_folder_and_its_subfolders_are_refused_in_any_spelling() {
        let mut s = State::new();
        let Some(root) = platform::current().system_root() else {
            return;
        };
        for typed in [
            root.clone(),
            root.join("System32"),
            PathBuf::from(format!("{}\\", root.display())),
        ] {
            add_now(&mut s, typed);
            assert!(s.queue.is_empty());
            let message = s.error.clone().unwrap_or_default();
            assert!(message.contains("protected system folder"), "{message}");
        }
        if cfg!(windows) {
            add_now(
                &mut s,
                PathBuf::from(root.display().to_string().to_lowercase()),
            );
            assert!(s.queue.is_empty() && s.error.is_some());
        }
    }

    #[test]
    fn missing_path_is_refused_with_a_message() {
        let mut s = State::new();
        let missing = std::env::temp_dir().join("folder-lookup-no-such-folder-8f3a");
        add_now(&mut s, missing.clone());
        assert!(s.queue.is_empty());
        assert!(s
            .error
            .clone()
            .unwrap_or_default()
            .contains("does not exist"));
        assert_eq!(s.input, missing.display().to_string());
    }

    #[test]
    fn existing_folder_is_accepted_and_a_file_is_not() {
        let mut s = State::new();
        add_now(&mut s, std::env::temp_dir());
        assert_eq!(s.queue.len(), 1);
        assert!(s.error.is_none());
        let file = std::env::temp_dir().join("folder-lookup-start-test.txt");
        std::fs::write(&file, b"x").unwrap();
        add_now(&mut s, file.clone());
        assert_eq!(s.queue.len(), 1, "a file does not join the queue");
        assert!(s.error.is_some());
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn queue_add_remove_and_start() {
        let mut s = State::sample();
        assert!(matches!(s.update(Message::StartScan), Action::None));
        let c = PathBuf::from("C:\\");
        s.update(Message::ToggleDrive(c.clone()));
        s.update(Message::ToggleDrive(PathBuf::from("D:\\")));
        assert_eq!(s.queue.len(), 2);
        s.update(Message::ToggleDrive(c));
        assert_eq!(s.queue, vec![PathBuf::from("D:\\")]);
        s.update(Message::SetKind(ScanKind::Quick));
        s.update(Message::SetMode(ScanMode::Performance));
        match s.update(Message::StartScan) {
            Action::Begin(req) => {
                assert_eq!(req.starts, vec![PathBuf::from("D:\\")]);
                assert_eq!(req.options.kind, ScanKind::Quick);
                assert_eq!(req.options.mode, ScanMode::Performance);
            }
            other => panic!("expected Begin, got {other:?}"),
        }
    }

    #[test]
    fn remembered_mode_and_last_path_come_back() {
        let mut s = State::sample();
        assert_eq!(s.mode(), ScanMode::Normal);
        s.restore(ScanMode::Performance, Some(Path::new("D:\\Projects")));
        assert_eq!(s.mode(), ScanMode::Performance);
        assert_eq!(s.input, "D:\\Projects");
        assert!(s.queue.is_empty(), "the path is only put in the box");
    }

    #[test]
    fn bad_typed_path_keeps_the_queue_and_shows_an_error() {
        let mut s = State::new();
        s.update(Message::PathInput(
            std::env::temp_dir()
                .join("folder-lookup-no-such-folder-1c2d")
                .display()
                .to_string(),
        ));
        let action = s.update(Message::AddTyped);
        assert!(s.queue.is_empty(), "nothing is decided before the answer");
        answer(&mut s, action);
        assert!(s.queue.is_empty());
        assert!(s.error.is_some());
        s.update(Message::PathInput(String::new()));
        assert!(s.error.is_none());
    }

    #[test]
    fn adding_a_path_only_sends_a_check_and_shows_checking() {
        let mut s = State::new();
        // A path that does not exist: update must come back at once without touching the disk.
        let slow = std::env::temp_dir().join("folder-lookup-no-such-7c1e");
        s.update(Message::PathInput(slow.display().to_string()));
        assert!(!s.is_busy() || s.drives_loading);
        let action = s.update(Message::AddTyped);
        assert!(matches!(action, Action::CheckPath { .. }));
        assert!(s.checking.is_some());
        assert!(s.queue.is_empty() && s.error.is_none());
        // The answer ends the pending state.
        answer(&mut s, action);
        assert!(s.checking.is_none());
        assert!(s.error.is_some());
        assert_eq!(s.input, slow.display().to_string());
    }

    #[test]
    fn an_older_answer_is_dropped() {
        let mut s = State::new();
        let first = s.begin_check(std::env::temp_dir(), false);
        let second = s.begin_check(std::env::temp_dir().join("folder-lookup-gone-5e1"), false);
        // The first answer comes late: it is stale and changes nothing.
        answer(&mut s, first);
        assert!(s.queue.is_empty() && s.error.is_none());
        assert!(s.checking.is_some(), "still waiting for the newest check");
        answer(&mut s, second);
        assert!(s.checking.is_none());
        assert!(s.error.is_some() && s.queue.is_empty());
    }

    #[test]
    fn typing_drops_the_answer_of_a_typed_check_but_not_a_picked_one() {
        let mut s = State::new();
        s.update(Message::PathInput(
            std::env::temp_dir().display().to_string(),
        ));
        let typed = s.update(Message::AddTyped);
        s.update(Message::PathInput("D:\\New".to_string()));
        answer(&mut s, typed);
        assert!(s.queue.is_empty(), "the old text no longer counts");
        assert_eq!(s.input, "D:\\New");

        let picked = s.begin_check(std::env::temp_dir(), false);
        s.update(Message::PathInput("D:\\Newer".to_string()));
        answer(&mut s, picked);
        assert_eq!(s.queue.len(), 1, "a picked folder still joins the queue");
        assert_eq!(s.input, "D:\\Newer", "the text being typed is left alone");
    }

    #[test]
    fn health_details_and_selecting_a_drive_are_separate() {
        // AC-14.2: opening the reading does not select the drive.
        let mut s = State::sample();
        let root = PathBuf::from("C:\\");
        s.update(Message::Health(health::Message::Open(root.clone())));
        assert!(s.details_open() && s.queue.is_empty());
        s.update(Message::Health(health::Message::Close));
        s.update(Message::ToggleDrive(root));
        assert!(!s.details_open() && s.queue.len() == 1);
    }

    #[test]
    fn the_start_screen_survives_the_restart_and_starts_nothing() {
        // AC-14.16, 14.20: what goes out as arguments comes back the same.
        let mut s = State::sample();
        s.update(Message::ToggleDrive(PathBuf::from("E:\\")));
        s.update(Message::ToggleDrive(PathBuf::from("C:\\")));
        s.update(Message::PathInput("D:\\Half typed".into()));
        s.update(Message::SetKind(ScanKind::Quick));
        s.update(Message::SetMode(ScanMode::Performance));
        s.update(Message::IncludeCloud(true));
        let Action::Elevate(state) = s.update(Message::Health(health::Message::Elevate)) else {
            panic!("expected a restart request");
        };
        // A second press while Windows asks does nothing.
        assert!(matches!(
            s.update(Message::Health(health::Message::Elevate)),
            Action::None
        ));
        let mut next = State::sample();
        next.restore_restart(&state, false);
        assert_eq!(next.queue, s.queue);
        assert_eq!(next.input, "D:\\Half typed");
        assert_eq!(
            (next.kind, next.mode),
            (ScanKind::Quick, ScanMode::Performance)
        );
        assert!(next.include_cloud && next.notice.is_none());
        next.restore_restart(&state, true);
        assert!(next.notice.is_some());

        // No scan can start while Windows asks (review M2).
        assert!(!s.can_start());
        assert!(matches!(s.update(Message::StartScan), Action::None));

        // Declined: same screen, and the button can be pressed again (AC-14.19).
        s.restart_failed(&CoreError::ElevationDeclined);
        assert_eq!(s.queue.len(), 2);
        assert!(s.can_start());
        assert!(matches!(
            s.update(Message::Health(health::Message::Elevate)),
            Action::Elevate(_)
        ));
    }

    #[test]
    fn the_drive_list_arrives_after_the_window_is_up() {
        let mut s = State::new();
        assert!(s.drives.is_empty() && s.drives_loading);
        let drive = sample_drives().remove(0);
        s.update(Message::DrivesListed(Ok(vec![drive.clone()])));
        assert!(!s.drives_loading);
        assert_eq!(s.drives, vec![drive]);
        s.update(Message::DrivesListed(Err(CoreError::Io("no".into()))));
        assert!(s.drives.is_empty() && s.drives_error.is_some());
    }
}
