//! Drive health on the start screen (F14, tasks H5, H6, H11): the second half of a drive card,
//! the details view, "Refresh health" and the "Run as administrator" offer. Mockups:
//! `design\07-health.html`.
//!
//! The readings come from the core's `HealthService`. They are kept here, in memory only
//! (AC-14.11). Nothing in this file asks a drive by itself or asks for administrator rights.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::SystemTime;

use folder_lookup::core::contract::{
    AssessedDisk, CoreError, DiskBus, DiskHealth, DriveHealth, DriveInfo, DriveKind, HealthEvent,
    HealthService, Reading, SmartStatus, Unavailable, Verdict, VerdictReason,
};
use folder_lookup::core::health::offer_run_as_administrator;
use iced::widget::text::Wrapping;
use iced::widget::{button, center, column, container, opaque, row, scrollable, text, Space};
use iced::{Alignment, Background, Color, Element, Length};

use super::results::{format_date_time, unix_secs};
use super::theme::{self, Btn, Tokens, Tone};

#[derive(Debug, Clone)]
pub enum Message {
    /// Timer while a reading runs: takes the answers that arrived.
    Poll,
    /// "Refresh health".
    Refresh,
    /// "Health details" on the card of this drive.
    Open(PathBuf),
    /// Close the details view.
    Close,
    /// "Run as administrator". The start screen turns it into a restart request.
    Elevate,
}

/// Where the restart as administrator stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Restart {
    #[default]
    Idle,
    /// The Windows prompt is open.
    Waiting,
    Declined,
    Failed,
}

#[derive(Default)]
pub struct State {
    service: Option<Arc<dyn HealthService>>,
    readings: HashMap<PathBuf, DriveHealth>,
    /// Drives that have not answered in the running reading.
    pending: HashSet<PathBuf>,
    events: Option<Receiver<HealthEvent>>,
    read_at: Option<SystemTime>,
    details: Option<PathBuf>,
    restart: Restart,
    /// Why the last restart failed, in words for the user (M3).
    restart_error: Option<String>,
    /// This system can restart as administrator.
    can_elevate: bool,
    elevated: bool,
}

impl State {
    /// Gives the screen its reader. Without one (tests) no drive is ever asked.
    pub fn connect(&mut self, service: Arc<dyn HealthService>, can_elevate: bool, elevated: bool) {
        self.service = Some(service);
        self.can_elevate = can_elevate;
        self.elevated = elevated;
    }

    /// Starts a reading of `drives` in the background (AC-14.6). Ignored while one runs.
    pub fn read(&mut self, drives: &[DriveInfo]) {
        let Some(service) = &self.service else { return };
        if self.events.is_some() || drives.is_empty() {
            return;
        }
        self.pending = drives.iter().map(|d| d.root.clone()).collect();
        self.events = Some(service.read(drives.to_vec()));
    }

    /// True while answers are still expected.
    pub fn is_reading(&self) -> bool {
        self.events.is_some()
    }

    /// Takes the answers that arrived; never waits.
    pub fn poll(&mut self) {
        let Some(events) = &self.events else { return };
        let finished = loop {
            match events.try_recv() {
                Ok(HealthEvent::Drive(health)) => {
                    self.pending.remove(&health.root);
                    self.readings.insert(health.root.clone(), health);
                }
                Ok(HealthEvent::Finished) | Err(TryRecvError::Disconnected) => break true,
                Err(TryRecvError::Empty) => break false,
            }
        };
        if finished {
            self.events = None;
            self.pending.clear();
            self.read_at = Some(SystemTime::now());
        }
    }

    pub fn open(&mut self, root: PathBuf) {
        self.details = Some(root);
    }

    pub fn close(&mut self) {
        self.details = None;
    }

    pub fn details_open(&self) -> bool {
        self.details.is_some()
    }

    pub fn set_restart(&mut self, restart: Restart) {
        self.restart = restart;
    }

    pub fn restart(&self) -> Restart {
        self.restart
    }

    /// What to show for a failed restart.
    pub fn restart_failed(&mut self, error: &CoreError) {
        self.restart_error = Some(error.to_string());
        self.restart = match error {
            CoreError::ElevationDeclined => Restart::Declined,
            _ => Restart::Failed,
        };
    }

    /// The drives that may report more with administrator rights, when the button is offered
    /// at all (AC-14.14). Empty means no button.
    fn offered_for(&self, drives: &[DriveInfo]) -> Vec<String> {
        let readings: Vec<DriveHealth> = drives
            .iter()
            .filter_map(|d| self.readings.get(&d.root).cloned())
            .collect();
        if !offer_run_as_administrator(self.can_elevate, self.elevated, &readings) {
            return Vec::new();
        }
        readings
            .iter()
            .filter(|r| r.needs_administrator())
            .map(|r| short_name(&r.root))
            .collect()
    }

    // ----- views -----

    /// The "Drives" heading with the time of the reading and the refresh button.
    pub fn heading(&self, t: Tokens) -> Element<'_, Message> {
        let mut line = row![
            text("Drives").font(theme::DISPLAY_BOLD).size(16),
            Space::new().width(Length::Fill),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let system_supported = self.readings.values().all(|r| !not_on_this_system(r));
        if self.service.is_some() && system_supported {
            let status = if self.is_reading() {
                "Reading drive health...".to_string()
            } else {
                self.read_at.map_or_else(String::new, |at| {
                    format!("Health read on {}", format_date_time(unix_secs(at)))
                })
            };
            line = line.push(text(status).size(12.5).color(t.ink_2)).push(
                button(text("Refresh health").size(13))
                    .padding([4, 11])
                    .style(theme::button_style(t, Btn::Normal))
                    .on_press_maybe((!self.is_reading()).then_some(Message::Refresh)),
            );
        }
        line.into()
    }

    /// The health half of a drive card: the word, the "Health details" control and one line.
    /// It is a sibling of the select button, never inside it.
    pub fn card_part<'a>(
        &'a self,
        t: Tokens,
        drive: &'a DriveInfo,
        drives: &[DriveInfo],
    ) -> Element<'a, Message> {
        let (word, tone, line) = self.card_text(drive, drives);
        column![
            row![
                super::start::badge(t, word, tone),
                Space::new().width(Length::Fill),
                button(text("Health details").size(12.5))
                    .padding([1, 4])
                    .style(theme::button_style(t, Btn::Quiet))
                    .on_press(Message::Open(drive.root.clone())),
            ]
            .align_y(Alignment::Center),
            text(line).size(12.5).color(t.ink_2),
        ]
        .spacing(4)
        .into()
    }

    /// Word, tone and second line of a card. The word is never colour alone (AC-14.1).
    fn card_text(&self, drive: &DriveInfo, drives: &[DriveInfo]) -> (&'static str, Tone, String) {
        match self.current(&drive.root) {
            None if self.service.is_some() => {
                ("Checking...", Tone::Plain, "Reading drive health".into())
            }
            None => ("Not available", Tone::Plain, "Not read".into()),
            Some(health) => {
                let others = same_disk_as(health, drives, &self.readings);
                (
                    health.verdict.label(),
                    verdict_tone(health.verdict),
                    card_line(health, drive.kind, &others),
                )
            }
        }
    }

    /// "Life left: 97%" for the drive card, or no line when the wear is not known.
    pub fn life_line(&self, drive: &DriveInfo) -> Option<String> {
        let health = self.current(&drive.root)?;
        life_left(health, drive.kind).map(|p| format!("Life left: {p}%"))
    }

    /// The reading to show for a drive: none while it is being read again.
    fn current(&self, root: &Path) -> Option<&DriveHealth> {
        let health = self.readings.get(root);
        match health {
            // A drive that is never asked keeps its answer during a refresh.
            Some(h) if self.pending.contains(root) && is_asked(h) => None,
            other => other,
        }
    }

    /// The "Run as administrator" box below the cards, if it is offered (AC-14.14, 14.15).
    pub fn offer(
        &self,
        t: Tokens,
        drives: &[DriveInfo],
        scanning: bool,
    ) -> Option<Element<'_, Message>> {
        let need = self.offered_for(drives);
        if need.is_empty() {
            return None;
        }
        let mut body = column![].spacing(10);
        match self.restart {
            Restart::Declined => {
                body = body.push(note(
                    t,
                    Tone::Note,
                    "Permission was not given. Nothing changed, and your scan order is kept.",
                ));
            }
            Restart::Failed => {
                body = body.push(note(
                    t,
                    Tone::Bad,
                    failed_words(self.restart_error.as_deref()),
                ));
            }
            Restart::Idle | Restart::Waiting => {}
        }
        let off = off_reason(scanning, self.restart);
        let mut words = column![
            text(format!(
                "{} may report more health data with administrator rights.",
                need.join(" and ")
            ))
            .font(theme::BODY_BOLD),
            text(
                "Folder Lookup restarts and uses these rights only to read drive health. Scan \
                 results not saved in history are lost. Windows asks you first."
            )
            .size(12.5)
            .color(t.ink_2),
        ]
        .spacing(3)
        .width(Length::Fill);
        if let Some(why) = off {
            words = words.push(text(why).size(12.5).font(theme::BODY_BOLD));
        }
        body = body.push(
            row![
                words,
                button(text("Run as administrator"))
                    .padding([6, 13])
                    .style(theme::button_style(t, Btn::Normal))
                    .on_press_maybe(off.is_none().then_some(Message::Elevate)),
            ]
            .spacing(18)
            .align_y(Alignment::Center),
        );
        Some(
            container(body)
                .padding([11, 13])
                .width(Length::Fill)
                .style(theme::card(t))
                .into(),
        )
    }

    /// The details view over `base`, when one is open (AC-14.2, 14.12).
    pub fn overlay<'a, M: 'a>(
        &'a self,
        t: Tokens,
        base: Element<'a, M>,
        drives: &'a [DriveInfo],
        wrap: impl Fn(Message) -> M + 'a,
    ) -> Element<'a, M> {
        let Some(drive) = self
            .details
            .as_ref()
            .and_then(|root| drives.iter().find(|d| d.root == *root))
        else {
            return base;
        };
        let card = self.details_card(t, drive, drives).map(wrap);
        let scrim = container(center(card))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(16)
            .style(|_| container::Style {
                background: Some(Background::Color(Color {
                    a: 0.5,
                    ..Color::BLACK
                })),
                ..container::Style::default()
            });
        iced::widget::stack![base, opaque(scrim)].into()
    }

    fn details_card<'a>(
        &'a self,
        t: Tokens,
        drive: &'a DriveInfo,
        drives: &[DriveInfo],
    ) -> Element<'a, Message> {
        let title = match &drive.label {
            Some(label) => format!("Health of {} ({label})", short_name(&drive.root)),
            None => format!("Health of {}", short_name(&drive.root)),
        };
        let health = self.current(&drive.root);
        let mut body = column![text(title).font(theme::DISPLAY_BOLD).size(20)].spacing(14);
        match health {
            None => {
                body = body.push(summary(
                    t,
                    "Checking...",
                    Tone::Plain,
                    "The drive is being asked now. This takes 5 seconds at most.".into(),
                ));
            }
            Some(health) => {
                body = body.push(summary(
                    t,
                    health.verdict.label(),
                    verdict_tone(health.verdict),
                    why(health),
                ));
                match health.verdict {
                    Verdict::Caution => {
                        body = body.push(note(
                            t,
                            Tone::Note,
                            "Back up this drive soon. This drive may still work for a long time, \
                             but it shows early warning signs.",
                        ));
                    }
                    Verdict::Failing => {
                        body = body.push(note(
                            t,
                            Tone::Bad,
                            "Back up this drive now, then replace it. It may stop working without \
                             further warning.",
                        ));
                    }
                    Verdict::Good | Verdict::NotAvailable => {}
                }
                let others = same_disk_as(health, drives, &self.readings);
                if !others.is_empty() {
                    body = body.push(text(format!(
                        "{} is on the same disk, so it has the same reading.",
                        others.join(" and ")
                    )));
                }
                body = body.push(tables(t, health, drive.kind));
                if health.verdict == Verdict::Good {
                    body = body.push(
                        text(
                            "\"Good\" does not guarantee that the drive will not fail. Keep a \
                             backup of anything you need.",
                        )
                        .color(t.ink_2),
                    );
                }
            }
        }
        body = body.push(
            text(format!(
                "{} Folder Lookup only reads. It changes nothing on the drive.",
                read_line(health)
            ))
            .size(12.5)
            .color(t.ink_2),
        );

        let mut foot = row![].spacing(8).align_y(Alignment::Center);
        if health.is_none_or(is_asked) {
            foot = foot.push(
                button(text("Refresh health"))
                    .padding([6, 13])
                    .style(theme::button_style(t, Btn::Normal))
                    .on_press_maybe((!self.is_reading()).then_some(Message::Refresh)),
            );
        }
        foot = foot.push(Space::new().width(Length::Fill)).push(
            button(text("Close"))
                .padding([6, 16])
                .style(theme::button_style(t, Btn::Main))
                .on_press(Message::Close),
        );

        container(
            column![
                scrollable(container(body).padding([22, 24])).height(Length::Shrink),
                container(foot).padding([14, 24]).width(Length::Fill),
            ]
            .width(Length::Fill),
        )
        .width(560)
        .style(theme::card(t))
        .into()
    }
}

/// The message after a failed restart, with the reason when there is one (M3).
fn failed_words(reason: Option<&str>) -> String {
    let mut out = "The app could not restart as administrator.".to_string();
    if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
        out.push(' ');
        out.push_str(&capitalised(reason));
        if !reason.ends_with(['.', '!', '?']) {
            out.push('.');
        }
    }
    out.push_str(" Nothing changed, and your scan order is kept.");
    // Some reasons already say what to do next.
    if !out.contains("try again") {
        out.push_str(" You can try again.");
    }
    out
}

/// Why the administrator button is off, if it is (AC-14.15).
fn off_reason(scanning: bool, restart: Restart) -> Option<&'static str> {
    if scanning {
        Some("Not possible while a scan is running. Wait for it to finish, or cancel it.")
    } else if restart == Restart::Waiting {
        Some("Waiting for your answer in the Windows prompt.")
    } else {
        None
    }
}

fn verdict_tone(verdict: Verdict) -> Tone {
    match verdict {
        Verdict::Good => Tone::Good,
        Verdict::Caution => Tone::Note,
        Verdict::Failing => Tone::Bad,
        Verdict::NotAvailable => Tone::Plain,
    }
}

/// `C:` for `C:\`; the whole path where there is no drive letter.
fn short_name(root: &Path) -> String {
    let full = root.display().to_string();
    let trimmed = full.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        full
    } else {
        trimmed.to_string()
    }
}

fn not_on_this_system(health: &DriveHealth) -> bool {
    health.unavailable == Some(Unavailable::NotSupportedOnSystem)
}

/// False for drives that are never queried: there is nothing to refresh.
fn is_asked(health: &DriveHealth) -> bool {
    let fixed = |why| {
        matches!(
            why,
            Some(
                Unavailable::NetworkOrCloud
                    | Unavailable::NotSupportedOnSystem
                    | Unavailable::VirtualDisk
            )
        )
    };
    !(fixed(health.unavailable)
        || (!health.disks.is_empty() && health.disks.iter().all(|d| fixed(d.health.unavailable))))
}

/// The other drive letters that sit on exactly the same disks (AC-14.10).
fn same_disk_as(
    health: &DriveHealth,
    drives: &[DriveInfo],
    readings: &HashMap<PathBuf, DriveHealth>,
) -> Vec<String> {
    let numbers = |h: &DriveHealth| h.disks.iter().map(|d| d.health.disk).collect::<Vec<_>>();
    let mine = numbers(health);
    if mine.is_empty() {
        return Vec::new();
    }
    drives
        .iter()
        .filter(|d| d.root != health.root)
        .filter(|d| readings.get(&d.root).is_some_and(|h| numbers(h) == mine))
        .map(|d| short_name(&d.root))
        .collect()
}

/// `The drive was removed` from `the drive was removed`.
fn capitalised(words: &str) -> String {
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Why a drive or disk has no verdict, as a card line.
fn reason_line(why: Unavailable, kind: DriveKind) -> String {
    match why {
        Unavailable::NetworkOrCloud if kind == DriveKind::Network => "Network drive".into(),
        Unavailable::NetworkOrCloud => "Cloud drive".into(),
        Unavailable::Asleep => "Asleep. Press Refresh health.".into(),
        other => capitalised(other.label()),
    }
}

/// The second line of a card.
fn card_line(health: &DriveHealth, kind: DriveKind, others: &[String]) -> String {
    // AC-14.23: a "Good" drive with a flag this app does not know never says "no problems".
    let unknown_flag = health.disks.iter().any(|d| {
        d.assessment
            .reasons
            .contains(&VerdictReason::UnknownWarningFlag)
    });
    if health.verdict == Verdict::Good && unknown_flag {
        return UNKNOWN_FLAG_LINE.into();
    }
    if health.disks.len() > 1 {
        let count = health.disks.len();
        if health.incomplete {
            let silent = health
                .disks
                .iter()
                .filter(|d| d.assessment.verdict == Verdict::NotAvailable)
                .count();
            return format!("{silent} of {count} disks gave no verdict");
        }
        return format!("On {count} disks, worst shown");
    }
    let Some(disk) = health.disks.first() else {
        return reason_line(
            health.unavailable.unwrap_or(Unavailable::NotSupported),
            kind,
        );
    };
    match health.verdict {
        Verdict::Failing => "Back up this drive now".into(),
        Verdict::Caution => disk
            .assessment
            .reasons
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(". "),
        Verdict::Good if !others.is_empty() => {
            format!("No problems. Same disk as {}", others.join(" and "))
        }
        Verdict::Good if some_missing(&disk.health) => "Some values not available".into(),
        Verdict::Good => "No problems reported".into(),
        Verdict::NotAvailable => {
            let h = &disk.health;
            // A disk with a health report keeps its reason in the assessment only.
            let why = disk
                .assessment
                .reasons
                .iter()
                .find_map(|r| match r {
                    VerdictReason::NoReport(why) => Some(*why),
                    _ => None,
                })
                .or(h.unavailable)
                .unwrap_or(Unavailable::NotReported);
            let counts = [h.reallocated, h.pending, h.uncorrectable];
            if why != Unavailable::NotReported {
                reason_line(why, kind)
            } else if counts.iter().any(|c| c.known().is_some())
                || h.power_on_hours.known().is_some()
            {
                "Values read, no overall verdict".into()
            } else if let Some(c) = h.temperature_c.known() {
                format!("Temperature only, {c} \u{00B0}C")
            } else {
                reason_line(why, kind)
            }
        }
    }
}

/// True when a value that applies to this disk was not reported.
fn some_missing(h: &DiskHealth) -> bool {
    rows(h, DriveKind::Unknown)
        .iter()
        .any(|r| r.value == NOT_AVAILABLE)
}

/// The sentences under the verdict in the details view.
fn why(health: &DriveHealth) -> String {
    match health.disks.as_slice() {
        [] => match health.unavailable {
            Some(Unavailable::NetworkOrCloud) => {
                "Network and cloud drives are never asked for health data.".into()
            }
            Some(why) => format!("{}.", capitalised(why.label())),
            None => "No disk was found for this drive.".into(),
        },
        [disk] => disk_why(disk),
        several => {
            let mut out = format!("This drive is spread over {} disks. ", several.len());
            out.push_str(if health.incomplete {
                "At least one of them gave no verdict."
            } else {
                "It takes the worst verdict."
            });
            out
        }
    }
}

fn disk_why(disk: &AssessedDisk) -> String {
    let h = &disk.health;
    let mut out: String = disk
        .assessment
        .reasons
        .iter()
        .map(|reason| match reason {
            VerdictReason::NoReport(Unavailable::NeedsAdministrator) => {
                "This drive may report more with administrator rights. You can choose \"Run as \
                 administrator\" on the start screen."
                    .to_string()
            }
            other => format!("{other}."),
        })
        .collect::<Vec<_>>()
        .join(" ");
    if disk.assessment.verdict == Verdict::Good && some_missing(h) {
        out.push_str(" It does not report every value.");
    }
    out
}

const UNKNOWN_FLAG_LINE: &str = "Unknown warning flag, no known problem";
const NOT_AVAILABLE: &str = "Not available";
const NOT_APPLY: &str = "Does not apply";

/// One line of the values table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    name: &'static str,
    value: String,
    /// The value is one of the reasons for the verdict.
    hit: bool,
}

fn shown<T: Copy>(reading: Reading<T>, format: impl FnOnce(T) -> String) -> String {
    match reading {
        Reading::Known(v) => format(v),
        Reading::Missing(_) => NOT_AVAILABLE.into(),
        Reading::DoesNotApply => NOT_APPLY.into(),
    }
}

/// `Warning: low spare, reduced reliability` from the NVMe critical-warning flags.
fn warning_words(flags: u8, unknown: bool) -> String {
    let mut names: Vec<&str> = [
        "low spare",
        "temperature",
        "reduced reliability",
        "read-only",
        "backup memory failed",
        "persistent memory unreliable",
    ]
    .iter()
    .enumerate()
    .filter(|(bit, _)| flags & (1 << bit) != 0)
    .map(|(_, name)| *name)
    .collect();
    if unknown {
        names.push("unknown flag");
    }
    if names.is_empty() {
        "Warning".into()
    } else {
        format!("Warning: {}", names.join(", "))
    }
}

/// 100 % minus the wear of the most worn disk, never below 0. None unless every disk of the
/// drive reports wear, so nothing is guessed. A hard disk has no wear (same rule as `rows`).
fn life_left(health: &DriveHealth, kind: DriveKind) -> Option<u32> {
    let mut worst = None;
    for disk in &health.disks {
        let h = &disk.health;
        if kind == DriveKind::Hdd && h.bus != DiskBus::Nvme {
            return None;
        }
        worst = worst.max(Some(h.wear_percent.known()?));
    }
    worst.map(|wear| 100u32.saturating_sub(wear))
}

/// The values of one disk (AC-14.2, 14.3): never 0 or blank for a value that was not read.
fn rows(h: &DiskHealth, kind: DriveKind) -> Vec<Row> {
    let nvme = h.bus == DiskBus::Nvme;
    let flags = h.nvme_warning.unwrap_or(0);
    let count = |n: u64| super::number(n);
    let row = |name, value, hit| Row { name, value, hit };
    let above = |r: Reading<u64>| r.known().is_some_and(|n| n > 0);

    // Bits 6 and 7 alone are no reason for the verdict: no warning marker (AC-14.23).
    let only_unknown = h.only_unknown_warning_flag();
    let smart = shown(h.smart_status(), |s| match (s, nvme) {
        _ if only_unknown => "Unknown warning flag".into(),
        (SmartStatus::NoWarning, true) => "No warnings".into(),
        (SmartStatus::NoWarning, false) => "No failure predicted".into(),
        (SmartStatus::Warning, true) => warning_words(flags, h.has_unknown_warning_flag()),
        (SmartStatus::Warning, false) => "Failure predicted".into(),
    });
    // A hard disk has no wear, whatever else it reports.
    let wear = if kind == DriveKind::Hdd && !nvme {
        NOT_APPLY.into()
    } else {
        shown(h.wear_percent, |p| format!("{p}% used"))
    };
    let mut out = vec![
        row(
            "SMART status",
            smart,
            !only_unknown && h.smart_status().known() == Some(SmartStatus::Warning),
        ),
        row(
            "Temperature",
            shown(h.temperature_c, |c| format!("{c} \u{00B0}C")),
            flags & 0b10 != 0,
        ),
        row("Power-on hours", shown(h.power_on_hours, count), false),
        row(
            "SSD wear",
            wear,
            h.wear_percent
                .known()
                .is_some_and(|w| w >= folder_lookup::core::health::WEAR_CAUTION_PERCENT),
        ),
        row(
            "Reallocated sectors",
            if nvme {
                NOT_APPLY.into()
            } else {
                shown(h.reallocated, count)
            },
            !nvme && above(h.reallocated),
        ),
    ];
    if nvme {
        let spare = shown(h.spare_percent, |p| match h.spare_threshold.known() {
            Some(limit) => format!("{p}% (warns below {limit}%)"),
            None => format!("{p}%"),
        });
        out.push(row("Spare capacity", spare, flags & 0b1 != 0));
        out.push(row(
            "Media errors",
            shown(h.media_errors, count),
            above(h.media_errors),
        ));
    } else {
        out.push(row(
            "Pending sectors",
            shown(h.pending, count),
            above(h.pending),
        ));
        out.push(row(
            "Uncorrectable sectors",
            shown(h.uncorrectable, count),
            above(h.uncorrectable),
        ));
    }
    out
}

/// True when the disk was never read, so there is no table to show.
fn unread(why: Option<Unavailable>) -> bool {
    matches!(
        why,
        Some(
            Unavailable::NetworkOrCloud
                | Unavailable::NotSupportedOnSystem
                | Unavailable::VirtualDisk
                | Unavailable::Asleep
        )
    )
}

fn table<'a>(t: Tokens, rows: Vec<Row>) -> Element<'a, Message> {
    let line = move || {
        container(Space::new())
            .width(Length::Fill)
            .height(1)
            .style(theme::rule(t.line))
    };
    let mut out = column![line()];
    for r in rows {
        let muted = r.value == NOT_AVAILABLE || r.value == NOT_APPLY;
        let value = if r.hit {
            format!("\u{26A0} {}", r.value)
        } else {
            r.value
        };
        let color = if r.hit {
            t.tone(Tone::Note).ink
        } else if muted {
            t.ink_3
        } else {
            t.ink
        };
        let cells = row![
            text(r.name).color(if r.hit { color } else { t.ink_2 }),
            Space::new().width(Length::Fill),
            text(value).color(color).wrapping(Wrapping::None),
        ]
        .spacing(20);
        let cells = container(cells).padding([6, 8]).width(Length::Fill);
        out = out.push(if r.hit {
            cells.style(theme::toned(t, Tone::Note, 0.0))
        } else {
            cells
        });
        out = out.push(line());
    }
    out.into()
}

/// One table, or one per disk for a volume spread over several (AC-14.10).
fn tables<'a>(t: Tokens, health: &DriveHealth, kind: DriveKind) -> Element<'a, Message> {
    let mut out = column![].spacing(12);
    match health.disks.as_slice() {
        // Asked, but nothing answered: every value is "Not available".
        [] if !unread(health.unavailable) => {
            let why = health.unavailable.unwrap_or(Unavailable::NotSupported);
            let mut none = rows(&DiskHealth::nothing(0, DiskBus::Unknown, why), kind);
            none.truncate(5);
            out = out.push(table(t, none));
        }
        [] => {}
        [disk] => {
            if !unread(disk.health.unavailable) {
                out = out.push(table(t, rows(&disk.health, kind)));
            }
        }
        several => {
            for disk in several {
                let verdict = disk.assessment.verdict;
                out = out.push(
                    row![
                        text(format!("Disk {}", disk.health.disk))
                            .font(theme::DISPLAY_BOLD)
                            .size(16),
                        Space::new().width(Length::Fill),
                        super::start::badge(t, verdict.label(), verdict_tone(verdict)),
                    ]
                    .align_y(Alignment::Center),
                );
                out = out.push(text(disk_why(disk)).size(13.5).color(t.ink_2));
                if !unread(disk.health.unavailable) {
                    out = out.push(table(t, rows(&disk.health, kind)));
                }
            }
        }
    }
    out.into()
}

/// "Read on ..." under the values.
fn read_line(health: Option<&DriveHealth>) -> String {
    let Some(health) = health else {
        return "Not read yet.".into();
    };
    let never = if health.disks.is_empty() {
        unread(health.unavailable)
    } else {
        health.disks.iter().all(|d| unread(d.health.unavailable))
    };
    match health.disks.iter().map(|d| d.health.read_at).max() {
        Some(at) if !never => format!("Read on {}.", format_date_time(unix_secs(at))),
        _ => "Not read.".into(),
    }
}

fn summary<'a>(
    t: Tokens,
    word: &'static str,
    tone: Tone,
    sentences: String,
) -> Element<'a, Message> {
    row![
        super::start::badge(t, word, tone),
        text(sentences).width(Length::Fill),
    ]
    .spacing(12)
    .into()
}

fn note<'a>(t: Tokens, tone: Tone, words: impl Into<String>) -> Element<'a, Message> {
    container(row![text("\u{26A0}"), text(words.into()).width(Length::Fill)].spacing(10))
        .padding([9, 12])
        .width(Length::Fill)
        .style(theme::toned(t, tone, 4.0))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_lookup::core::fake::{fake_drive_health, FakeHealthService};
    use folder_lookup::core::health::{combine, sector_count};
    use std::time::Duration;

    // The order of the scripted states in `core::fake`.
    const GOOD: usize = 0;
    const CAUTION: usize = 1;
    const FAILING: usize = 2;
    const ADMIN: usize = 3;
    const NETWORK: usize = 7;
    const SEVERAL: usize = 8;
    const PARTIAL: usize = 9;

    fn drive(root: &str, kind: DriveKind) -> DriveInfo {
        DriveInfo {
            root: root.into(),
            label: None,
            kind,
            total_bytes: 1,
            free_bytes: 1,
        }
    }

    fn line(case: usize, kind: DriveKind) -> String {
        card_line(&fake_drive_health("X".into(), case), kind, &[])
    }

    /// Reads the scripted states for `drives` and waits for the end.
    fn read(drives: &[DriveInfo], first_case: usize, can_elevate: bool, elevated: bool) -> State {
        let mut s = State::default();
        s.connect(
            Arc::new(FakeHealthService {
                delay: Duration::ZERO,
                first_case,
            }),
            can_elevate,
            elevated,
        );
        s.read(drives);
        let start = std::time::Instant::now();
        while s.is_reading() {
            assert!(start.elapsed() < Duration::from_secs(5), "no end");
            std::thread::sleep(Duration::from_millis(2));
            s.poll();
        }
        s
    }

    #[test]
    fn every_card_says_its_verdict_in_words() {
        // AC-14.1
        let drives = [drive("A", DriveKind::Ssd)];
        let mut idle = State::default();
        idle.connect(Arc::new(FakeHealthService::default()), true, false);
        assert_eq!(idle.card_text(&drives[0], &drives).0, "Checking...");
        for (case, word) in [
            (GOOD, "Good"),
            (CAUTION, "Caution"),
            (FAILING, "Failing"),
            (ADMIN, "Not available"),
        ] {
            let s = read(&drives, case, true, false);
            assert_eq!(s.card_text(&drives[0], &drives).0, word);
        }
        assert_eq!(line(GOOD, DriveKind::Ssd), "No problems reported");
        assert_eq!(line(FAILING, DriveKind::Ssd), "Back up this drive now");
        assert_eq!(line(ADMIN, DriveKind::Hdd), "Needs administrator");
        assert_eq!(line(NETWORK, DriveKind::Network), "Network drive");
        assert_eq!(line(NETWORK, DriveKind::Unknown), "Cloud drive");
        assert_eq!(
            line(SEVERAL, DriveKind::Ssd),
            "1 of 2 disks gave no verdict"
        );
        assert_eq!(
            line(PARTIAL, DriveKind::Hdd),
            "Values read, no overall verdict"
        );
    }

    #[test]
    fn a_missing_value_is_never_zero_or_blank() {
        // AC-14.3
        for case in 0..10 {
            let health = fake_drive_health("X".into(), case);
            for disk in &health.disks {
                for r in rows(&disk.health, DriveKind::Unknown) {
                    assert!(!r.value.is_empty(), "{case} {}", r.name);
                }
            }
        }
        let silent = DiskHealth::nothing(0, DiskBus::Sata, Unavailable::NotSupported);
        assert!(rows(&silent, DriveKind::Unknown)
            .iter()
            .all(|r| r.value == NOT_AVAILABLE));
        let wear = |kind| rows(&silent, kind)[3].value.clone();
        assert_eq!(wear(DriveKind::Hdd), NOT_APPLY);
        let nvme = fake_drive_health("X".into(), GOOD);
        let values = rows(&nvme.disks[0].health, DriveKind::Ssd);
        assert_eq!(values[4].name, "Reallocated sectors");
        assert_eq!(values[4].value, NOT_APPLY);
        assert_eq!(values.len(), 7);
    }

    #[test]
    fn warnings_mark_their_values_and_name_the_rules() {
        // AC-14.2, 14.4
        let health = fake_drive_health("X".into(), CAUTION);
        let marked: Vec<_> = rows(&health.disks[0].health, DriveKind::Ssd)
            .into_iter()
            .filter(|r| r.hit)
            .map(|r| r.name)
            .collect();
        assert_eq!(marked, ["SSD wear", "Media errors"]);
        assert_eq!(
            warning_words(0b101, false),
            "Warning: low spare, reduced reliability"
        );
        let words = why(&health);
        assert!(
            words.contains("Wear is 93% used.") && words.contains("Media errors: 2."),
            "{words}"
        );
    }

    /// The fake good NVMe disk with these warning flags, assessed by the core.
    fn flagged(flags: u8) -> DriveHealth {
        let mut disk = fake_drive_health("X".into(), GOOD).disks[0].health.clone();
        disk.nvme_warning = Some(flags);
        combine("X".into(), vec![disk])
    }

    fn smart_row(health: &DriveHealth) -> Row {
        rows(&health.disks[0].health, DriveKind::Ssd).remove(0)
    }

    #[test]
    fn an_unknown_warning_flag_is_named_and_never_says_no_warnings() {
        // AC-14.23
        for flags in [0x40, 0x80, 0xC0] {
            let health = flagged(flags);
            assert_eq!(health.verdict, Verdict::Good, "{flags:#x}");
            let line = card_line(&health, DriveKind::Ssd, &["P".into()]);
            assert_eq!(line, "Unknown warning flag, no known problem");
            let row = smart_row(&health);
            assert_eq!(
                (row.value.as_str(), row.hit),
                ("Unknown warning flag", false)
            );
            let words = why(&health);
            assert!(words.contains("warning flag this app does not know"));
            assert!(!words.contains("no warnings") && !words.contains("No problems reported"));
        }
        // A volume over two disks says it too.
        let two = combine(
            "X".into(),
            [flagged(0), flagged(0x40)]
                .iter()
                .map(|h| h.disks[0].health.clone())
                .collect(),
        );
        assert_eq!(
            card_line(&two, DriveKind::Ssd, &[]),
            "Unknown warning flag, no known problem"
        );
        // With a known bit the marker stays and the card line follows the verdict.
        let health = flagged(0x41);
        assert_eq!(health.verdict, Verdict::Failing);
        let row = smart_row(&health);
        assert_eq!(row.value, "Warning: low spare, unknown flag");
        assert!(row.hit);
        assert_eq!(
            card_line(&health, DriveKind::Ssd, &[]),
            "Back up this drive now"
        );
    }

    #[test]
    fn an_unclear_sector_count_is_not_available_and_gives_the_reason() {
        // AC-14.22
        let mut disk = fake_drive_health("X".into(), GOOD).disks[0].health.clone();
        disk.bus = DiskBus::Sata;
        disk.nvme_warning = None;
        disk.failure_predicted = Some(false);
        disk.media_errors = Reading::DoesNotApply;
        disk.wear_percent = Reading::DoesNotApply;
        disk.reallocated = sector_count(Some(65_536));
        disk.pending = sector_count(Some(65_535));
        disk.uncorrectable = sector_count(Some(0));
        let caution = combine("X".into(), vec![disk.clone()]);
        assert_eq!(caution.verdict, Verdict::Caution);
        let values = rows(&disk, DriveKind::Hdd);
        assert_eq!(values[4].value, NOT_AVAILABLE);
        assert!(!values[4].hit && values[5].hit);

        disk.pending = sector_count(Some(0));
        let health = combine("X".into(), vec![disk]);
        assert_eq!(health.verdict, Verdict::NotAvailable);
        assert_eq!(
            card_line(&health, DriveKind::Hdd, &[]),
            "A sector count could not be read reliably"
        );
        assert!(why(&health).contains("could not be read reliably"));
    }

    /// One drive's reading made of NVMe disks with these wear values.
    fn worn(wears: &[Reading<u32>]) -> DriveHealth {
        let disk = fake_drive_health("X".into(), GOOD).disks[0].health.clone();
        let disks = wears.iter().map(|w| {
            let mut d = disk.clone();
            d.wear_percent = *w;
            d
        });
        combine("X".into(), disks.collect())
    }

    #[test]
    fn life_left_is_100_minus_wear_and_never_below_0() {
        for (wear, left) in [(0, 100), (3, 97), (100, 0), (130, 0), (u32::MAX, 0)] {
            let health = worn(&[Reading::Known(wear)]);
            assert_eq!(life_left(&health, DriveKind::Ssd), Some(left), "{wear}");
        }
        // Over several disks the most worn one counts.
        let two = worn(&[Reading::Known(5), Reading::Known(40)]);
        assert_eq!(life_left(&two, DriveKind::Ssd), Some(60));
    }

    #[test]
    fn life_left_is_not_guessed() {
        let missing = Reading::Missing(Unavailable::NotSupported);
        for wears in [
            &[missing][..],
            &[Reading::DoesNotApply],
            &[Reading::Known(3), missing],
            &[Reading::Known(3), Reading::DoesNotApply],
            &[],
        ] {
            assert_eq!(life_left(&worn(wears), DriveKind::Ssd), None, "{wears:?}");
        }
        // A hard disk has no wear, even if a number arrives.
        let mut sata = worn(&[Reading::Known(3)]);
        sata.disks[0].health.bus = DiskBus::Sata;
        assert_eq!(life_left(&sata, DriveKind::Hdd), None);
    }

    #[test]
    fn the_drive_card_has_a_life_line_only_with_a_reading() {
        let drives = [drive("A", DriveKind::Ssd)];
        assert_eq!(State::default().life_line(&drives[0]), None, "not read");
        let mut s = read(&drives, GOOD, true, false);
        assert_eq!(s.life_line(&drives[0]).as_deref(), Some("Life left: 97%"));
        s.read(&drives);
        assert_eq!(s.life_line(&drives[0]), None, "checking again");
    }

    #[test]
    fn a_failed_restart_keeps_the_reason() {
        // AC-14.19, review M3
        let long = "The list of chosen folders is too long to restart with. Remove some and try \
                    again.";
        let mut s = State::default();
        s.restart_failed(&CoreError::InvalidInput(long.into()));
        let words = failed_words(s.restart_error.as_deref());
        assert!(words.contains(long), "{words}");
        assert_eq!(words.matches("try again").count(), 1, "{words}");
        let words = failed_words(Some("access is denied"));
        assert!(
            words.contains("Access is denied. Nothing changed"),
            "{words}"
        );
        assert!(words.ends_with("You can try again."));
    }

    #[test]
    fn refresh_reads_again_and_keeps_drives_that_are_never_asked() {
        // AC-14.6
        let drives = [drive("A", DriveKind::Ssd), drive("N", DriveKind::Network)];
        let mut s = read(&drives, NETWORK - 1, true, false);
        // A is asleep (asked again), N is a network drive (never asked).
        assert!(!s.is_reading() && s.read_at.is_some());
        s.read(&drives);
        assert!(s.is_reading());
        assert!(s.current(Path::new("A")).is_none(), "checking again");
        assert!(s.current(Path::new("N")).is_some(), "answer kept");
        assert_eq!(s.card_text(&drives[0], &drives).0, "Checking...");
    }

    #[test]
    fn the_button_needs_a_drive_that_asks_for_it_and_no_rights_yet() {
        // AC-14.14
        let drives = [drive("A", DriveKind::Ssd), drive("B", DriveKind::Hdd)];
        let offered =
            |first, can, elevated| read(&drives, first, can, elevated).offered_for(&drives);
        assert_eq!(offered(ADMIN - 1, true, false), ["B"]);
        assert!(
            offered(ADMIN - 1, true, true).is_empty(),
            "already elevated"
        );
        assert!(offered(ADMIN - 1, false, false).is_empty(), "other system");
        assert!(offered(GOOD, true, false).is_empty(), "no drive asks");
    }

    #[test]
    fn the_button_is_off_during_a_scan_and_after_a_refused_prompt_stays() {
        // AC-14.15, 14.19
        assert!(off_reason(true, Restart::Idle)
            .unwrap()
            .contains("scan is running"));
        assert!(off_reason(false, Restart::Waiting).is_some());
        assert_eq!(off_reason(false, Restart::Declined), None);
        let mut s = State::default();
        s.restart_failed(&CoreError::ElevationDeclined);
        assert_eq!(s.restart(), Restart::Declined);
        s.restart_failed(&CoreError::Io("x".into()));
        assert_eq!(s.restart(), Restart::Failed);
    }

    #[test]
    fn two_letters_on_one_disk_name_each_other() {
        // AC-14.10
        let drives = [drive("D", DriveKind::Ssd), drive("P", DriveKind::Ssd)];
        let mut readings = HashMap::new();
        for d in &drives {
            readings.insert(d.root.clone(), fake_drive_health(d.root.clone(), GOOD));
        }
        let others = same_disk_as(&readings[Path::new("D")], &drives, &readings);
        assert_eq!(others, ["P"]);
        let line = card_line(&readings[Path::new("D")], DriveKind::Ssd, &others);
        assert_eq!(line, "No problems. Same disk as P");
    }
}
