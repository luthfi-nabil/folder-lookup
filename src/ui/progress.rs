//! The progress screen (task F3): files and folders found, size so far, time, the current
//! folder, the scan queue, the 200,000-item notice and the 2 GB memory warning, and the two
//! cancel buttons (AC-1.5, AC-3.4, AC-4.3a).
//!
//! The screen only shows what the core reports. The app (see `mod.rs`) merges progress events
//! so this view changes at most every 100 ms.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use folder_lookup::core::contract::{
    CoreError, DriveKind, ResultState, ScanKind, ScanMode, ScanNotice, ScanProgress, ScanResult,
    NORMAL_MODE_ITEM_LIMIT, NORMAL_MODE_NOTICE_ITEMS,
};
use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, progress_bar, row, scrollable, stack, text, Space};
use iced::{Alignment, Element, Length};

use super::theme::{self, Btn, Fill, Tokens, Tone};
use super::{clock, failure_text, kind_label, mode_word, notice_text, number, size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    /// "Cancel this scan" or the single "Cancel scan": stop the current item, keep its partial
    /// tree and go on with the queue.
    CancelThis,
    /// "Cancel all": stop the current item and drop the rest of the queue.
    CancelAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ItemStatus {
    Waiting,
    Scanning,
    /// Text shown under the path, for example `Finished, 41.20 GB`.
    Done(String),
    Failed(String),
}

#[derive(Debug, Clone)]
struct Item {
    path: PathBuf,
    status: ItemStatus,
}

pub struct State {
    kind: ScanKind,
    mode: ScanMode,
    items: Vec<Item>,
    current: usize,
    drive_kind: DriveKind,
    started: Instant,
    /// Newest counters from the core. Merged by the app, so one redraw per 100 ms at most.
    pub latest: Option<ScanProgress>,
    /// Notices of the running item, in the order they came (limit near, memory warning).
    pub notices: Vec<ScanNotice>,
    /// "Cancel" was pressed and the scanner has not stopped yet.
    pub stopping: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new(ScanKind::Full, ScanMode::Normal, Vec::new())
    }
}

impl State {
    pub fn new(kind: ScanKind, mode: ScanMode, starts: Vec<PathBuf>) -> Self {
        Self {
            kind,
            mode,
            items: starts
                .into_iter()
                .map(|path| Item {
                    path,
                    status: ItemStatus::Waiting,
                })
                .collect(),
            current: 0,
            drive_kind: DriveKind::Unknown,
            started: Instant::now(),
            latest: None,
            notices: Vec::new(),
            stopping: false,
        }
    }

    /// Adds a notice from the core; a notice of the same kind replaces the older one.
    pub fn add_notice(&mut self, notice: ScanNotice) {
        let same =
            |a: &ScanNotice, b: &ScanNotice| std::mem::discriminant(a) == std::mem::discriminant(b);
        self.notices.retain(|n| !same(n, &notice));
        self.notices.push(notice);
    }

    /// The text of the first queue item that could not run, if any.
    pub fn first_failure(&self) -> Option<String> {
        self.items.iter().find_map(|i| match &i.status {
            ItemStatus::Failed(text) => Some(text.clone()),
            _ => None,
        })
    }

    pub fn item_started(&mut self, index: usize, drive_kind: DriveKind) {
        self.current = index;
        self.drive_kind = drive_kind;
        self.latest = None;
        self.notices.clear();
        self.stopping = false;
        if let Some(item) = self.items.get_mut(index) {
            item.status = ItemStatus::Scanning;
        }
    }

    pub fn item_finished(&mut self, index: usize, result: &ScanResult) {
        let s = &result.summary;
        let text = match s.state {
            ResultState::Complete => format!("Finished, {}", size(s.total_size)),
            ResultState::Partial(reason) => {
                format!(
                    "Kept what was found, {} ({})",
                    size(s.total_size),
                    reason.label()
                )
            }
        };
        if let Some(item) = self.items.get_mut(index) {
            item.status = ItemStatus::Done(text);
        }
        self.stopping = false;
    }

    pub fn item_failed(&mut self, index: usize, error: CoreError) {
        if let Some(item) = self.items.get_mut(index) {
            item.status = ItemStatus::Failed(failure_text(&error));
        }
        self.stopping = false;
    }

    fn current_path(&self) -> String {
        self.items
            .get(self.current)
            .map_or(String::new(), |i| i.path.display().to_string())
    }

    pub fn view(&self, t: Tokens, now: Instant) -> Element<'_, Message> {
        let many = self.items.len() > 1;
        let mut page = column![];
        for notice in &self.notices {
            let tone = match notice {
                ScanNotice::NearNormalLimit { .. } => Tone::Note,
                ScanNotice::MemoryWarning { .. } => Tone::Warn,
            };
            page = page.push(banner(t, tone, notice_text(notice)));
        }
        page = page
            .push(row![self.main_column(t, now, many), self.queue_column(t)].height(Length::Fill));
        container(page)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::area(t, Fill::Ground))
            .into()
    }

    fn main_column(&self, t: Tokens, now: Instant, many: bool) -> Element<'_, Message> {
        let (files, folders, bytes, elapsed, folder) = match &self.latest {
            Some(p) => (
                p.files,
                p.folders,
                p.bytes,
                p.elapsed,
                p.current_folder.display().to_string(),
            ),
            None => (0, 0, 0, Duration::ZERO, self.current_path()),
        };
        let path = self.current_path();
        let verb = if self.stopping {
            "Stopping the scan of"
        } else {
            "Scanning"
        };
        let kind_word = match self.kind {
            ScanKind::Quick => "Quick",
            ScanKind::Full => "Full",
        };
        let queue_part = if many {
            format!(
                ". {} of {} in the queue",
                self.current + 1,
                self.items.len()
            )
        } else {
            String::new()
        };
        let drive_word = match self.drive_kind {
            DriveKind::Network => "network drive",
            other => kind_label(other),
        };

        let heading = column![
            text(format!("{verb} {path}"))
                .font(theme::DISPLAY_BOLD)
                .size(24)
                .wrapping(Wrapping::None),
            text(format!(
                "{kind_word} scan, {} mode, {drive_word}{queue_part}",
                mode_word(self.mode)
            ))
            .color(t.ink_2),
        ]
        .spacing(4);

        let count = column![
            text(number(files)).font(theme::DISPLAY).size(76),
            text("files found").color(t.ink_2),
        ];

        let fact = |label: &'static str, value: String| {
            column![
                text(label).color(t.ink_2),
                text(value).font(theme::DISPLAY).size(22),
            ]
        };
        let facts = row![
            fact("Folders", number(folders)),
            fact("Size so far", size(bytes)),
            fact("Time", clock(elapsed)),
        ]
        .spacing(40);

        let meter = if self.mode == ScanMode::Normal && self.kind == ScanKind::Full {
            self.limit_meter(t, files + folders)
        } else {
            self.busy_bar(t, now)
        };

        let current = container(
            column![
                text("Current folder").size(12.5).color(t.ink_2),
                text(folder).wrapping(Wrapping::None),
            ]
            .spacing(2),
        )
        .padding([12, 14])
        .width(Length::Fill)
        .style(theme::card(t));

        let actions: Element<'_, Message> = if self.stopping {
            button(text("Stopping, keeping what was found").size(15))
                .padding([10, 18])
                .style(theme::button_style(t, Btn::Normal))
                .into()
        } else if many {
            row![
                button(text("Cancel this scan").size(15))
                    .padding([10, 18])
                    .style(theme::button_style(t, Btn::Normal))
                    .on_press(Message::CancelThis),
                button(text("Cancel all").size(15))
                    .padding([10, 18])
                    .style(theme::button_style(t, Btn::Quiet))
                    .on_press(Message::CancelAll),
            ]
            .spacing(10)
            .into()
        } else {
            button(text("Cancel scan").size(15))
                .padding([10, 18])
                .style(theme::button_style(t, Btn::Normal))
                .on_press(Message::CancelThis)
                .into()
        };

        container(
            column![
                heading,
                count,
                facts,
                meter,
                current,
                Space::new().height(Length::Fill),
                actions
            ]
            .spacing(24),
        )
        .padding([26, 32])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// Normal mode: a ruler against the 500,000-item limit, marked at the 200,000 notice.
    fn limit_meter(&self, t: Tokens, found: u64) -> Element<'_, Message> {
        let share = (found as f32 / NORMAL_MODE_ITEM_LIMIT as f32).clamp(0.0, 1.0);
        let notice_at = (NORMAL_MODE_NOTICE_ITEMS * 100 / NORMAL_MODE_ITEM_LIMIT) as u16;
        let bar = progress_bar(0.0..=1.0, share)
            .length(Length::Fill)
            .girth(18)
            .style(theme::ruler_style(t));
        let mark = row![
            Space::new().width(Length::FillPortion(notice_at)),
            container(Space::new())
                .width(3)
                .height(18)
                .style(theme::rule(t.mark)),
            Space::new().width(Length::FillPortion(100 - notice_at)),
        ];
        let scale = row![
            text("0 files and folders")
                .size(12.5)
                .color(t.ink_2)
                .width(Length::FillPortion(notice_at)),
            text(format!("{} notice", number(NORMAL_MODE_NOTICE_ITEMS)))
                .size(12.5)
                .color(t.ink_2)
                .width(Length::FillPortion(25)),
            text(format!(
                "{} normal mode stops here",
                number(NORMAL_MODE_ITEM_LIMIT)
            ))
            .size(12.5)
            .color(t.ink_2)
            .align_x(Alignment::End)
            .width(Length::FillPortion(100 - notice_at - 25)),
        ];
        column![stack![bar, mark], scale].spacing(5).into()
    }

    /// Performance mode has no limit, so the bar only shows that work goes on.
    fn busy_bar(&self, t: Tokens, now: Instant) -> Element<'_, Message> {
        const WIDTH: u16 = 220;
        const TRAVEL: u16 = 780;
        let ms = now.saturating_duration_since(self.started).as_millis() as u64 % 3600;
        let phase = if ms < 1800 { ms } else { 3600 - ms } as f32 / 1800.0;
        let left = (phase * f32::from(TRAVEL)) as u16;
        let track = container(row![
            Space::new().width(Length::FillPortion(left.max(1))),
            container(Space::new())
                .width(Length::FillPortion(WIDTH))
                .height(18)
                .style(theme::rule(t.measure)),
            Space::new().width(Length::FillPortion((TRAVEL - left).max(1))),
        ])
        .width(Length::Fill)
        .height(18)
        .style(move |_| container::Style {
            background: Some(iced::Background::Color(t.sunken)),
            border: iced::Border {
                color: t.line,
                width: 1.0,
                radius: 1.0.into(),
            },
            ..container::Style::default()
        });
        track.into()
    }

    /// The scan order on the right (AC-1.4).
    fn queue_column(&self, t: Tokens) -> Element<'_, Message> {
        let mut list = column![].spacing(0);
        for (i, item) in self.items.iter().enumerate() {
            let current = i == self.current && item.status == ItemStatus::Scanning;
            let status = match &item.status {
                ItemStatus::Waiting => "Waiting".to_string(),
                ItemStatus::Scanning if self.stopping => "Stopping".to_string(),
                ItemStatus::Scanning => "Scanning now".to_string(),
                ItemStatus::Done(s) => s.clone(),
                ItemStatus::Failed(s) => format!("Could not scan: {s}"),
            };
            let name = if current {
                text(item.path.display().to_string())
                    .font(theme::BODY_BOLD)
                    .wrapping(Wrapping::None)
            } else {
                text(item.path.display().to_string()).wrapping(Wrapping::None)
            };
            let mark = if matches!(item.status, ItemStatus::Done(_)) {
                text("\u{2713}").color(t.tone(Tone::Good).ink)
            } else {
                text("")
            };
            list = list.push(
                container(
                    row![
                        text((i + 1).to_string())
                            .font(theme::DISPLAY)
                            .color(t.ink_3)
                            .width(16),
                        column![name, text(status).size(12.5).color(t.ink_2)].width(Length::Fill),
                        mark,
                    ]
                    .spacing(9)
                    .align_y(Alignment::Center),
                )
                .padding([8, 0])
                .width(Length::Fill),
            );
        }
        container(
            column![
                text("Scan order").font(theme::DISPLAY_BOLD).size(16),
                scrollable(list).height(Length::Fill),
            ]
            .spacing(8),
        )
        .padding([24, 20])
        .width(300)
        .height(Length::Fill)
        .style(theme::area(t, Fill::Surface))
        .into()
    }
}

/// A full-width banner above the content it describes.
fn banner<'a, M: 'a>(t: Tokens, tone: Tone, message: String) -> Element<'a, M> {
    let icon = match tone {
        Tone::Note => "\u{2139}",
        _ => "\u{26A0}",
    };
    container(
        row![text(icon), text(message).width(Length::Fill)]
            .spacing(12)
            .align_y(Alignment::Center),
    )
    .padding([9, 20])
    .width(Length::Fill)
    .style(theme::toned(t, tone, 0.0))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_stack_and_a_newer_one_of_the_same_kind_replaces_the_older() {
        let mut s = State::default();
        s.add_notice(ScanNotice::NearNormalLimit {
            items: 200_001,
            limit: 500_000,
        });
        s.add_notice(ScanNotice::MemoryWarning { bytes: 1 << 31 });
        assert_eq!(s.notices.len(), 2, "limit and memory notices both show");
        s.add_notice(ScanNotice::MemoryWarning { bytes: 3 << 30 });
        assert_eq!(s.notices.len(), 2);
        assert_eq!(
            s.notices.last(),
            Some(&ScanNotice::MemoryWarning { bytes: 3 << 30 })
        );
        s.item_started(0, DriveKind::Ssd);
        assert!(s.notices.is_empty(), "the next item starts clean");
    }

    #[test]
    fn the_first_failed_item_is_reported() {
        let mut s = State::new(
            ScanKind::Full,
            ScanMode::Normal,
            vec![PathBuf::from("X:\\gone"), PathBuf::from("D:\\")],
        );
        assert_eq!(s.first_failure(), None);
        s.item_failed(0, CoreError::PathNotFound(PathBuf::from("X:\\gone")));
        assert!(s.first_failure().unwrap().contains("does not exist"));
    }

    #[test]
    fn item_flow_updates_status_and_clears_stopping() {
        let mut s = State::new(
            ScanKind::Full,
            ScanMode::Normal,
            vec![PathBuf::from("C:\\"), PathBuf::from("D:\\")],
        );
        assert_eq!(s.items[0].status, ItemStatus::Waiting);
        s.item_started(0, DriveKind::Ssd);
        s.stopping = true;
        assert_eq!(s.items[0].status, ItemStatus::Scanning);
        s.item_failed(0, CoreError::Cancelled);
        assert!(!s.stopping);
        s.item_started(1, DriveKind::Hdd);
        assert_eq!(s.current, 1);
        assert_eq!(s.drive_kind, DriveKind::Hdd);
        assert!(s.latest.is_none() && s.notices.is_empty());
    }
}
