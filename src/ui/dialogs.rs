//! Dialogs and alerts (task F6): the CSV export dialog (AC-9.1, 9.5, 9.6), the drive-disconnected
//! alert (AC-11.1, 11.2) and the "no longer there" message for Show in file manager (AC-8.1,
//! 8.3). Looks follow `design\05-export.html` and `design\06-messages.html`.
//!
//! The administrator explanation (AC-2.1, 2.2) is not here: it waits for a decision on whether
//! the quick scan keeps the administrator route.
//!
//! How it fits: `State` holds the alerts and at most one dialog. `update` turns a button press
//! into an [`Action`] for the app, which runs the slow part (the save picker, the export, the
//! existence check) off the UI thread and hands the answer back through `location_chosen`,
//! `export_finished` or `opened`. Nothing here touches the disk.
//!
//! Times are shown in local time (`platform::localtime`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use folder_lookup::core::contract::{
    CoreError, DestinationCheck, ExportReport, ExportRequest, ExportScope, ExportService,
    QueryRequest, ScanKind, ScanMode,
};
use folder_lookup::core::open_location::open_location as core_open_location;
use iced::widget::text::Wrapping;
use iced::widget::{
    button, center, column, container, opaque, radio, row, stack, text, text_input, tooltip, Space,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Theme};

use super::results::{format_date, format_date_time, iso_date, local_clock, unix_secs};
use super::theme::{self, Btn, Tokens, Tone};
use super::{number, off_thread};

/// Builds the export service for one scope. The app supplies it, so F8 can swap in the real core.
pub type ServiceFor = Arc<dyn Fn(ExportScope) -> Arc<dyn ExportService> + Send + Sync>;

/// What the results screen knows about the list the user is looking at.
#[derive(Debug, Clone)]
pub struct ExportContext {
    /// The path that was scanned.
    pub scan_path: PathBuf,
    /// A whole-drive scan: a location on that drive is allowed after a notice (AC-9.5).
    pub whole_drive: bool,
    /// Quick scan result: the file marks every row approximate.
    pub approximate: bool,
    /// The search, sort and filter behind "What I see".
    pub query: QueryRequest,
    /// Rows in the list right now (a closed folder is one row).
    pub visible_rows: u64,
    /// Every entry of the scan.
    pub total_rows: u64,
    /// "What I see" is the starting choice while a search or size filter is on.
    pub filtered: bool,
}

/// A scan the user can start again from the "no longer there" message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rescan {
    pub path: PathBuf,
    pub kind: ScanKind,
    pub mode: ScanMode,
    /// When the scan was taken, for the message text.
    pub taken_at: SystemTime,
}

/// What the app asked the platform to do, kept to describe the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRequest {
    pub path: PathBuf,
    /// Set for an item of a scan; `None` for the exported file.
    pub rescan: Option<Rescan>,
}

/// The answer of [`open_location`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opened {
    Done,
    /// The path does not exist any more (AC-8.3).
    Missing,
    Failed(String),
}

/// Shows `path` in the platform's file manager (AC-8.1) through `core::open_location`. It reads
/// metadata only; the item itself is never opened or run (AC-8.2). Slow on a dead network
/// drive, so call it off the UI thread.
pub fn open_location(path: &Path) -> Opened {
    match core_open_location(path) {
        Ok(()) => Opened::Done,
        Err(CoreError::PathNotFound(_)) => Opened::Missing,
        Err(e) => Opened::Failed(e.to_string()),
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    DismissAlert(u64),
    Scope(ExportScope),
    ChangeLocation,
    Export,
    Close,
    ShowExported,
    ScanAgain,
}

/// What the app must do after a press.
pub enum Action {
    None,
    /// Open the save picker, starting in `dir` with the suggested `name`.
    PickLocation {
        dir: Option<PathBuf>,
        name: String,
    },
    Export {
        service: Arc<dyn ExportService>,
        request: ExportRequest,
    },
    /// Show the saved file in the file manager.
    ShowInFileManager(PathBuf),
    Rescan(Rescan),
}

/// A persistent alert (AC-11.2): stays until the user dismisses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    id: u64,
    drive: PathBuf,
    at: SystemTime,
}

impl Alert {
    /// `E:\ was disconnected at 14:21 on 19 Dec 2026.` (local time, AC-11.2)
    pub fn headline(&self) -> String {
        let secs = unix_secs(self.at);
        format!(
            "{} was disconnected at {} on {}.",
            self.drive.display(),
            local_clock(secs),
            format_date(secs)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    /// The check runs off the UI thread and has not answered yet (I5).
    Checking,
    Allowed,
    Notice(String),
    Refused(String),
}

enum Phase {
    Form,
    Writing,
    Done(ExportReport),
    Failed(String),
}

struct ExportDialog {
    ctx: ExportContext,
    service_for: ServiceFor,
    scope: ExportScope,
    destination: PathBuf,
    check: Check,
    /// Which check request the dialog waits for; an answer with another number is stale.
    check_token: u64,
    phase: Phase,
    started: Instant,
}

/// A destination check the app must run off the UI thread, then answer with
/// `State::check_finished(token, ..)`.
pub struct CheckRequest {
    pub token: u64,
    pub service: Arc<dyn ExportService>,
    pub destination: PathBuf,
}

enum Dialog {
    Export(Box<ExportDialog>),
    Missing {
        path: String,
        rescan: Option<Rescan>,
    },
    CannotOpen {
        path: String,
        error: String,
    },
}

pub struct State {
    alerts: Vec<Alert>,
    next_alert: u64,
    dialog: Option<Dialog>,
    next_check: u64,
    pending_check: Option<CheckRequest>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self {
            alerts: Vec::new(),
            next_alert: 1,
            dialog: None,
            next_check: 0,
            pending_check: None,
        }
    }

    // ----- alerts -----

    pub fn alert_disconnected(&mut self, drive: PathBuf, at: SystemTime) {
        let id = self.next_alert;
        self.next_alert += 1;
        self.alerts.push(Alert { id, drive, at });
    }

    #[cfg(test)]
    fn alerts(&self) -> &[Alert] {
        &self.alerts
    }

    // ----- dialog state -----

    pub fn is_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// True while the CSV is being written; the app keeps its animation timer on.
    pub fn is_busy(&self) -> bool {
        matches!(
            &self.dialog,
            Some(Dialog::Export(d)) if matches!(d.phase, Phase::Writing)
        )
    }

    pub fn open_export(&mut self, ctx: ExportContext, service_for: ServiceFor) {
        let scope = if ctx.filtered {
            ExportScope::WhatISee
        } else {
            ExportScope::WholeScan
        };
        let destination = default_destination(SystemTime::now());
        let dialog = ExportDialog {
            ctx,
            service_for,
            scope,
            destination,
            check: Check::Checking,
            check_token: 0,
            phase: Phase::Form,
            started: Instant::now(),
        };
        self.dialog = Some(Dialog::Export(Box::new(dialog)));
        self.recheck();
    }

    /// Asks for the destination to be checked again, off the UI thread. The dialog shows
    /// "Checking" until the answer comes; an answer to an older request is dropped.
    fn recheck(&mut self) {
        let Some(Dialog::Export(d)) = &mut self.dialog else {
            return;
        };
        self.next_check += 1;
        d.check_token = self.next_check;
        d.check = Check::Checking;
        self.pending_check = Some(CheckRequest {
            token: self.next_check,
            service: (d.service_for)(d.scope),
            destination: d.destination.clone(),
        });
    }

    /// The check the app has to run now, if a dialog change asked for one.
    pub fn take_check(&mut self) -> Option<CheckRequest> {
        self.pending_check.take()
    }

    /// The answer of a destination check. A stale answer (a newer check was asked, or the dialog
    /// is closed) is dropped.
    pub fn check_finished(&mut self, token: u64, result: Result<DestinationCheck, CoreError>) {
        let Some(Dialog::Export(d)) = &mut self.dialog else {
            return;
        };
        if d.check_token != token {
            return;
        }
        d.check = match result {
            Ok(DestinationCheck::Allowed) => Check::Allowed,
            Ok(DestinationCheck::AllowedAfterNotice(notice)) => Check::Notice(notice),
            Err(CoreError::InsideScannedFolder(_)) => Check::Refused(format!(
                "This location is inside {}, which you scanned. Folder Lookup never writes into \
                 a scanned folder. Choose a location outside it.",
                d.ctx.scan_path.display()
            )),
            Err(other) => Check::Refused(other.to_string()),
        };
    }

    /// The answer to Show in file manager.
    pub fn opened(&mut self, request: &OpenRequest, outcome: Opened) {
        let path = request.path.display().to_string();
        match outcome {
            Opened::Done => {}
            Opened::Missing => {
                self.dialog = Some(Dialog::Missing {
                    path,
                    rescan: request.rescan.clone(),
                });
            }
            Opened::Failed(error) => {
                self.dialog = Some(Dialog::CannotOpen { path, error });
            }
        }
    }

    /// The save picker closed. `None` means the user cancelled.
    pub fn location_chosen(&mut self, chosen: Option<PathBuf>) {
        let (Some(Dialog::Export(d)), Some(mut path)) = (&mut self.dialog, chosen) else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        d.destination = path;
        if matches!(d.phase, Phase::Failed(_)) {
            d.phase = Phase::Form;
        }
        self.recheck();
    }

    /// The export ended.
    pub fn export_finished(&mut self, result: Result<ExportReport, CoreError>) {
        let Some(Dialog::Export(d)) = &mut self.dialog else {
            return;
        };
        d.phase = match result {
            Ok(report) => Phase::Done(report),
            Err(e) => Phase::Failed(e.to_string()),
        };
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::DismissAlert(id) => self.alerts.retain(|a| a.id != id),
            Message::Close => {
                if !self.is_busy() {
                    self.dialog = None;
                }
            }
            Message::Scope(scope) => {
                if let Some(Dialog::Export(d)) = &mut self.dialog {
                    if matches!(d.phase, Phase::Form | Phase::Failed(_)) {
                        d.scope = scope;
                        self.recheck();
                    }
                }
            }
            Message::ChangeLocation => {
                if let Some(Dialog::Export(d)) = &self.dialog {
                    if matches!(d.phase, Phase::Form | Phase::Failed(_)) {
                        return Action::PickLocation {
                            dir: d.destination.parent().map(Path::to_path_buf),
                            name: d
                                .destination
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        };
                    }
                }
            }
            Message::Export => {
                if let Some(Dialog::Export(d)) = &mut self.dialog {
                    let ready = matches!(d.phase, Phase::Form | Phase::Failed(_))
                        && !matches!(d.check, Check::Refused(_) | Check::Checking);
                    if ready {
                        d.phase = Phase::Writing;
                        d.started = Instant::now();
                        return Action::Export {
                            service: (d.service_for)(d.scope),
                            request: ExportRequest {
                                scope: d.scope,
                                destination: d.destination.clone(),
                                query: d.ctx.query.clone(),
                            },
                        };
                    }
                }
            }
            Message::ShowExported => {
                if let Some(Dialog::Export(d)) = &self.dialog {
                    if let Phase::Done(report) = &d.phase {
                        return Action::ShowInFileManager(report.path.clone());
                    }
                }
            }
            Message::ScanAgain => {
                if let Some(Dialog::Missing { rescan, .. }) = &mut self.dialog {
                    if let Some(rescan) = rescan.take() {
                        self.dialog = None;
                        return Action::Rescan(rescan);
                    }
                }
            }
        }
        Action::None
    }

    // ----- views -----

    /// The alerts, stacked under the title bar on every screen; `None` when there are none.
    pub fn alerts_view<'a>(&'a self, t: Tokens) -> Option<Element<'a, Message>> {
        if self.alerts.is_empty() {
            return None;
        }
        let mut list = column![];
        for alert in &self.alerts {
            let id = alert.id;
            list = list.push(
                container(
                    row![
                        text("\u{26A0}"),
                        column![
                            text(alert.headline()).font(theme::BODY_BOLD),
                            text(
                                "What was scanned is kept and marked partial. The scan moves \
                                 on to the next queued item, if there is one."
                            ),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        button(text("Dismiss").size(14).wrapping(Wrapping::None))
                            .padding([6, 13])
                            .style(theme::button_style(t, Btn::Normal))
                            .on_press(Message::DismissAlert(id)),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .padding([9, 20])
                .width(Length::Fill)
                .style(theme::toned(t, Tone::Bad, 0.0)),
            );
        }
        Some(list.into())
    }

    /// `base` with the open dialog on top. Without a dialog it is `base` unchanged. `wrap` turns
    /// the dialog's messages into the app's.
    pub fn overlay<'a, M: Clone + 'a>(
        &'a self,
        t: Tokens,
        base: Element<'a, M>,
        now: Instant,
        wrap: impl Fn(Message) -> M + 'a,
    ) -> Element<'a, M> {
        let Some(dialog) = &self.dialog else {
            return base;
        };
        let card = match dialog {
            Dialog::Export(d) => d.view(t, now),
            Dialog::Missing { path, rescan } => missing_view(t, path, rescan.as_ref()),
            Dialog::CannotOpen { path, error } => cannot_open_view(t, path, error),
        }
        .map(wrap);
        let scrim = container(center(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color {
                    a: 0.5,
                    ..Color::BLACK
                })),
                ..container::Style::default()
            });
        stack![base, opaque(scrim)].into()
    }
}

// ---------------------------------------------------------------------------------------
// Export dialog
// ---------------------------------------------------------------------------------------

/// `Folder Lookup 2026-12-19.csv` in the user's Documents folder (or home, or the current
/// folder when neither is known). Only a suggestion: nothing is created.
fn default_destination(now: SystemTime) -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let dir = home.map_or_else(PathBuf::new, |h| {
        let docs = h.join("Documents");
        if docs.is_dir() {
            docs
        } else {
            h
        }
    });
    dir.join(format!("Folder Lookup {}.csv", iso_date(unix_secs(now))))
}

impl ExportDialog {
    fn rows(&self) -> u64 {
        match self.scope {
            ExportScope::WhatISee => self.ctx.visible_rows,
            ExportScope::WholeScan => self.ctx.total_rows,
        }
    }

    /// The drive root of the scan, for the button of the whole-drive exception.
    fn drive_name(&self) -> String {
        self.ctx
            .scan_path
            .ancestors()
            .last()
            .map_or_else(|| "this drive".to_string(), |p| p.display().to_string())
    }

    fn view<'a>(&'a self, t: Tokens, now: Instant) -> Element<'a, Message> {
        match &self.phase {
            Phase::Writing => self.writing_view(t, now),
            Phase::Done(report) => self.done_view(t, report),
            Phase::Form | Phase::Failed(_) => self.form_view(t),
        }
    }

    fn form_view<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let mut body = column![].spacing(12);
        if let Phase::Failed(detail) = &self.phase {
            body = body.push(tone_box(
                t,
                Tone::Bad,
                "The file could not be written.",
                &format!(
                    "It may be open in another program. Close it there and try again, or \
                     choose another location. ({detail})"
                ),
            ));
        }
        if self.ctx.approximate {
            body = body.push(tone_box(
                t,
                Tone::Note,
                "These sizes are approximate.",
                "The file marks every row as approximate. Run a full scan first if you need \
                 exact sizes.",
            ));
        }
        let scope_option = |label: &'static str, detail: String, value: ExportScope| {
            column![
                radio(label, value, Some(self.scope), Message::Scope)
                    .style(theme::radio_style(t))
                    .size(16),
                container(text(detail).size(12.5).color(t.ink_2)).padding(iced::Padding {
                    left: 25.0,
                    ..iced::Padding::ZERO
                }),
            ]
            .spacing(2)
        };
        body = body.push(
            column![
                text("Rows").font(theme::BODY_BOLD).size(13),
                scope_option(
                    "What I see",
                    format!(
                        "{} rows, with your current search, sort and filter",
                        number(self.ctx.visible_rows)
                    ),
                    ExportScope::WhatISee
                ),
                scope_option(
                    "Whole scan",
                    format!("{} rows", number(self.ctx.total_rows)),
                    ExportScope::WholeScan
                ),
            ]
            .spacing(6),
        );
        let refused = matches!(self.check, Check::Refused(_));
        let shown = self.destination.display().to_string();
        body = body.push(
            column![
                text("Save to").font(theme::BODY_BOLD).size(13),
                row![
                    text_input("", &shown)
                        .padding([7, 9])
                        .style(theme::input_style(t, refused)),
                    button(text("Change").size(14).wrapping(Wrapping::None))
                        .padding([6, 13])
                        .style(theme::button_style(t, Btn::Normal))
                        .on_press(Message::ChangeLocation),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(4),
        );
        match &self.check {
            Check::Allowed => {}
            Check::Checking => {
                body = body.push(text("Checking this location...").size(13.5).color(t.ink_2));
            }
            Check::Notice(notice) => {
                body = body.push(tone_box(
                    t,
                    Tone::Note,
                    "This is on the drive you scanned.",
                    notice,
                ));
            }
            Check::Refused(reason) => {
                body = body.push(tone_box(t, Tone::Bad, "You cannot save here.", reason));
            }
        }
        body = body.push(
            text(
                "Columns: name, type, full path, parent folder, size in bytes, allocated size, \
                 item count, modified date, approximate.",
            )
            .size(12.5)
            .color(t.ink_2),
        );

        let label = match (&self.check, &self.phase) {
            (_, Phase::Failed(_)) => "Try again".to_string(),
            (Check::Notice(_), _) => format!("Export to {}", self.drive_name()),
            _ => "Export".to_string(),
        };
        let mut go = button(text(label).size(14).wrapping(Wrapping::None))
            .padding([6, 15])
            .style(theme::button_style(t, Btn::Main));
        if !refused && self.check != Check::Checking {
            go = go.on_press(Message::Export);
        }
        let foot = row![
            Space::new().width(Length::Fill),
            plain_button(t, "Cancel", Message::Close),
            go,
        ]
        .spacing(8);
        dialog_card(t, "Export to CSV", body.into(), foot.into())
    }

    fn writing_view<'a>(&'a self, t: Tokens, now: Instant) -> Element<'a, Message> {
        let body = column![
            text(self.destination.display().to_string()).size(13.5),
            busy_bar(
                t,
                now.saturating_duration_since(self.started).as_millis() as u64
            ),
            text(format!(
                "Writing {} rows. Please wait.",
                number(self.rows())
            ))
            .size(12.5)
            .color(t.ink_2),
        ]
        .spacing(10);
        dialog_card(t, "Exporting", body.into(), Space::new().into())
    }

    fn done_view<'a>(&'a self, t: Tokens, report: &ExportReport) -> Element<'a, Message> {
        let body = column![
            tone_box(
                t,
                Tone::Good,
                &format!("{} rows saved.", number(report.rows)),
                &report.path.display().to_string(),
            ),
            text("Excel shows accents and other alphabets in this file correctly.")
                .size(12.5)
                .color(t.ink_2),
        ]
        .spacing(10);
        let foot = row![
            Space::new().width(Length::Fill),
            plain_button(t, "Show in file manager", Message::ShowExported),
            main_button(t, "Close", Message::Close),
        ]
        .spacing(8);
        dialog_card(t, "Export finished", body.into(), foot.into())
    }
}

// ---------------------------------------------------------------------------------------
// Messages about a path
// ---------------------------------------------------------------------------------------

fn missing_view<'a>(t: Tokens, path: &str, rescan: Option<&Rescan>) -> Element<'a, Message> {
    let when = rescan.map_or(String::new(), |r| {
        format!(
            " after the scan on {}",
            format_date_time(unix_secs(r.taken_at))
        )
    });
    let advice = if rescan.is_some() {
        " Scan again to update the list."
    } else {
        ""
    };
    let body = column![
        text(path.to_string()).font(theme::BODY_BOLD),
        text(format!("It was moved, renamed or deleted{when}.{advice}")),
    ]
    .spacing(8);
    let mut foot = row![Space::new().width(Length::Fill)].spacing(8);
    if rescan.is_some() {
        foot = foot.push(plain_button(t, "Scan again", Message::ScanAgain));
    }
    foot = foot.push(main_button(t, "Close", Message::Close));
    dialog_card(t, "This item is no longer there", body.into(), foot.into())
}

fn cannot_open_view<'a>(t: Tokens, path: &str, error: &str) -> Element<'a, Message> {
    let body = column![
        text(path.to_string()).font(theme::BODY_BOLD),
        text(format!("The file manager could not be opened. {error}")),
    ]
    .spacing(8);
    let foot = row![
        Space::new().width(Length::Fill),
        main_button(t, "Close", Message::Close)
    ];
    dialog_card(t, "Could not show this item", body.into(), foot.into())
}

// ---------------------------------------------------------------------------------------
// Pieces
// ---------------------------------------------------------------------------------------

fn dialog_card<'a>(
    t: Tokens,
    title: &str,
    body: Element<'a, Message>,
    foot: Element<'a, Message>,
) -> Element<'a, Message> {
    container(
        column![
            text(title.to_string()).font(theme::DISPLAY_BOLD).size(21),
            body,
            foot
        ]
        .spacing(16),
    )
    .padding(22)
    .width(560)
    .style(theme::card(t))
    .into()
}

fn tone_box<'a>(t: Tokens, tone: Tone, bold: &str, rest: &str) -> Element<'a, Message> {
    let icon = match tone {
        Tone::Good => "\u{2713}",
        Tone::Note => "\u{2139}",
        _ => "\u{26A0}",
    };
    container(
        row![
            text(icon),
            column![
                text(bold.to_string()).font(theme::BODY_BOLD),
                text(rest.to_string()).size(13.5)
            ]
            .spacing(2)
            .width(Length::Fill),
        ]
        .spacing(10),
    )
    .padding([9, 12])
    .width(Length::Fill)
    .style(theme::toned(t, tone, 4.0))
    .into()
}

fn plain_button<'a>(t: Tokens, label: &str, message: Message) -> Element<'a, Message> {
    button(text(label.to_string()).size(14).wrapping(Wrapping::None))
        .padding([6, 15])
        .style(theme::button_style(t, Btn::Normal))
        .on_press(message)
        .into()
}

fn main_button<'a>(t: Tokens, label: &str, message: Message) -> Element<'a, Message> {
    button(text(label.to_string()).size(14).wrapping(Wrapping::None))
        .padding([6, 15])
        .style(theme::button_style(t, Btn::Main))
        .on_press(message)
        .into()
}

/// A thin bar with a block that moves back and forth: the export reports no progress.
fn busy_bar<'a>(t: Tokens, ms: u64) -> Element<'a, Message> {
    const BLOCK: u16 = 25;
    const REST: u16 = 75;
    let ms = ms % 3600;
    let phase = if ms < 1800 { ms } else { 3600 - ms } as f32 / 1800.0;
    let left = (phase * f32::from(REST)) as u16;
    container(row![
        Space::new().width(Length::FillPortion(left.max(1))),
        container(Space::new())
            .width(Length::FillPortion(BLOCK))
            .height(14)
            .style(move |_| container::Style {
                background: Some(Background::Color(t.measure)),
                ..container::Style::default()
            }),
        Space::new().width(Length::FillPortion((REST - left).max(1))),
    ])
    .width(Length::Fill)
    .style(move |_| container::Style {
        background: Some(Background::Color(t.sunken)),
        border: Border {
            color: t.line,
            width: 1.0,
            radius: 1.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

/// A tooltip with the full text, for cells that are cut short.
pub fn tip<'a, M: 'a>(
    t: Tokens,
    content: impl Into<Element<'a, M>>,
    full: String,
) -> Element<'a, M> {
    tooltip(
        content,
        container(text(full).size(12.5).width(Length::Shrink))
            .padding([8, 11])
            .max_width(560)
            .style(move |_: &Theme| container::Style {
                text_color: Some(t.chrome_ink),
                background: Some(Background::Color(t.chrome)),
                border: Border {
                    color: t.line_strong,
                    width: 1.0,
                    radius: 3.0.into(),
                },
                ..container::Style::default()
            }),
        tooltip::Position::FollowCursor,
    )
    .into()
}

/// The save picker. It only chooses a name; nothing is written here.
pub async fn pick_location(dir: Option<PathBuf>, name: String) -> Option<PathBuf> {
    let mut picker = rfd::AsyncFileDialog::new()
        .set_title("Save the CSV file")
        .set_file_name(name)
        .add_filter("CSV file", &["csv"]);
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        picker = picker.set_directory(dir);
    }
    picker.save_file().await.map(|h| h.path().to_path_buf())
}

/// Runs the check for Show in file manager off the UI thread.
pub async fn open_off_thread(path: PathBuf) -> Opened {
    off_thread(move || open_location(&path))
        .await
        .unwrap_or_else(|| Opened::Failed("The check stopped unexpectedly.".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_lookup::core::fake::FakeExport;
    use std::time::Duration;

    fn ctx(whole_drive: bool, filtered: bool) -> ExportContext {
        ExportContext {
            scan_path: PathBuf::from("scanned"),
            whole_drive,
            approximate: false,
            query: QueryRequest::new(0),
            visible_rows: 40,
            total_rows: 1000,
            filtered,
        }
    }

    fn service(whole_drive: bool) -> ServiceFor {
        Arc::new(move |scope| {
            Arc::new(FakeExport {
                scanned_roots: vec![PathBuf::from("scanned")],
                whole_drive,
                rows: if scope == ExportScope::WhatISee {
                    40
                } else {
                    1000
                },
            })
        })
    }

    /// Runs the check the app would run off the UI thread and delivers its answer.
    fn settle(s: &mut State) {
        if let Some(request) = s.take_check() {
            let result = request.service.check_destination(&request.destination);
            s.check_finished(request.token, result);
        }
    }

    fn open(whole_drive: bool, filtered: bool) -> State {
        let mut s = State::new();
        s.open_export(ctx(whole_drive, filtered), service(whole_drive));
        settle(&mut s);
        s
    }

    fn exporting(s: &State) -> &ExportDialog {
        match &s.dialog {
            Some(Dialog::Export(d)) => d,
            _ => panic!("no export dialog"),
        }
    }

    #[test]
    fn scope_starts_on_what_i_see_only_while_filtered() {
        assert_eq!(exporting(&open(false, true)).scope, ExportScope::WhatISee);
        assert_eq!(exporting(&open(false, false)).scope, ExportScope::WholeScan);
    }

    #[test]
    fn a_location_inside_the_scan_is_refused_and_blocks_export() {
        let mut s = open(false, false);
        s.location_chosen(Some(PathBuf::from("scanned").join("out.csv")));
        settle(&mut s);
        assert!(matches!(exporting(&s).check, Check::Refused(_)));
        assert!(matches!(s.update(Message::Export), Action::None));
        assert!(matches!(exporting(&s).phase, Phase::Form));
        // Another place clears the refusal.
        s.location_chosen(Some(PathBuf::from("elsewhere").join("out.csv")));
        settle(&mut s);
        assert_eq!(exporting(&s).check, Check::Allowed);
    }

    #[test]
    fn whole_drive_scan_allows_its_own_drive_after_a_notice() {
        let mut s = open(true, false);
        s.location_chosen(Some(PathBuf::from("scanned").join("out.csv")));
        settle(&mut s);
        assert!(matches!(exporting(&s).check, Check::Notice(_)));
        assert!(matches!(s.update(Message::Export), Action::Export { .. }));
    }

    #[test]
    fn picked_name_gets_a_csv_extension() {
        let mut s = open(false, false);
        s.location_chosen(Some(PathBuf::from("elsewhere").join("report")));
        settle(&mut s);
        assert_eq!(
            exporting(&s).destination,
            PathBuf::from("elsewhere").join("report.csv")
        );
        // A cancelled picker changes nothing.
        s.location_chosen(None);
        settle(&mut s);
        assert_eq!(
            exporting(&s).destination,
            PathBuf::from("elsewhere").join("report.csv")
        );
    }

    #[test]
    fn export_runs_once_then_ends_in_done_or_failed_with_retry() {
        let mut s = open(false, true);
        s.location_chosen(Some(PathBuf::from("elsewhere").join("a.csv")));
        settle(&mut s);
        let Action::Export { request, .. } = s.update(Message::Export) else {
            panic!("expected an export");
        };
        assert_eq!(request.scope, ExportScope::WhatISee);
        assert!(s.is_busy());
        // Pressing again, changing the scope or closing does nothing while it writes.
        assert!(matches!(s.update(Message::Export), Action::None));
        s.update(Message::Close);
        assert!(s.is_open());

        s.export_finished(Err(CoreError::Io("disk full".into())));
        assert!(matches!(exporting(&s).phase, Phase::Failed(_)));
        assert!(matches!(s.update(Message::Export), Action::Export { .. }));

        s.export_finished(Ok(ExportReport {
            path: PathBuf::from("elsewhere").join("a.csv"),
            rows: 40,
        }));
        assert!(matches!(
            s.update(Message::ShowExported),
            Action::ShowInFileManager(_)
        ));
        s.update(Message::Close);
        assert!(!s.is_open());
    }

    #[test]
    fn rows_follow_the_scope() {
        let mut s = open(false, false);
        assert_eq!(exporting(&s).rows(), 1000);
        s.update(Message::Scope(ExportScope::WhatISee));
        settle(&mut s);
        assert_eq!(exporting(&s).rows(), 40);
    }

    #[test]
    fn alert_stays_until_dismissed_and_names_drive_and_local_time() {
        let mut s = State::new();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_000_000 + 14 * 3600 + 21 * 60);
        s.alert_disconnected(PathBuf::from("E:\\"), at);
        s.alert_disconnected(PathBuf::from("F:\\"), at);
        let first = s.alerts()[0].clone();
        let text = first.headline();
        assert!(text.starts_with("E:\\ was disconnected at "), "{text}");
        assert!(text.contains(" on ") && !text.contains("UTC"), "{text}");
        // Other actions do not remove it.
        s.update(Message::Close);
        assert_eq!(s.alerts().len(), 2);
        s.update(Message::DismissAlert(first.id));
        assert_eq!(s.alerts().len(), 1);
        assert_eq!(s.alerts()[0].drive, PathBuf::from("F:\\"));
    }

    #[test]
    fn missing_item_offers_scan_again_only_for_scan_items() {
        let mut s = State::new();
        let rescan = Rescan {
            path: PathBuf::from("scanned"),
            kind: ScanKind::Full,
            mode: ScanMode::Normal,
            taken_at: SystemTime::UNIX_EPOCH,
        };
        let request = OpenRequest {
            path: PathBuf::from("scanned").join("gone.zip"),
            rescan: Some(rescan.clone()),
        };
        s.opened(&request, Opened::Done);
        assert!(!s.is_open());
        s.opened(&request, Opened::Missing);
        assert!(s.is_open());
        match s.update(Message::ScanAgain) {
            Action::Rescan(r) => assert_eq!(r, rescan),
            _ => panic!("expected a rescan"),
        }
        assert!(!s.is_open());
        s.opened(
            &OpenRequest {
                path: PathBuf::from("a.csv"),
                rescan: None,
            },
            Opened::Failed("no".into()),
        );
        assert!(matches!(s.update(Message::ScanAgain), Action::None));
        s.update(Message::Close);
        assert!(!s.is_open());
    }

    #[test]
    fn a_path_that_does_not_exist_is_reported_missing() {
        let gone = std::env::temp_dir().join("folder-lookup-no-such-item-0f3a9");
        assert_eq!(open_location(&gone), Opened::Missing);
    }

    #[test]
    fn default_name_carries_the_date() {
        let p = default_destination(SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_000_000));
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("Folder Lookup 20") && name.ends_with(".csv"),
            "{name}"
        );
    }

    #[test]
    fn the_check_runs_off_the_ui_thread_and_export_waits_for_it() {
        let mut s = State::new();
        s.open_export(ctx(false, false), service(false));
        // Nothing was asked of the file system yet: the dialog says "checking".
        assert_eq!(exporting(&s).check, Check::Checking);
        assert!(matches!(s.update(Message::Export), Action::None));
        let request = s.take_check().expect("a check was asked for");
        assert!(s.take_check().is_none(), "one request per change");
        let result = request.service.check_destination(&request.destination);
        s.check_finished(request.token, result);
        assert_eq!(exporting(&s).check, Check::Allowed);
        assert!(matches!(s.update(Message::Export), Action::Export { .. }));
    }

    #[test]
    fn a_stale_check_answer_is_dropped() {
        let mut s = open(false, false);
        s.location_chosen(Some(PathBuf::from("scanned").join("a.csv")));
        let first = s.take_check().unwrap();
        s.location_chosen(Some(PathBuf::from("elsewhere").join("b.csv")));
        let second = s.take_check().unwrap();
        // The slow first answer (refused) arrives after the second was asked: ignored.
        let late = first.service.check_destination(&first.destination);
        s.check_finished(first.token, late);
        assert_eq!(exporting(&s).check, Check::Checking);
        let result = second.service.check_destination(&second.destination);
        s.check_finished(second.token, result);
        assert_eq!(exporting(&s).check, Check::Allowed);
        // An answer after the dialog closed is ignored too.
        s.update(Message::Close);
        s.check_finished(second.token, Ok(DestinationCheck::Allowed));
        assert!(!s.is_open());
    }
}
