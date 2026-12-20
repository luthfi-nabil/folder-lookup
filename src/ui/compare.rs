//! The compare screen (task F7): two saved versions of one folder, side by side (AC-10.1, 10.2).
//! Look follows `design\04-compare.html`.
//!
//! The core answers with a flat list of changed items (`CompareResult::rows`). The screen shows
//! the biggest changes first and offers All / Changed / New / Removed. The list can be long, so
//! only the rows near the scroll position are built (rows have a fixed height).
//!
//! Dates are shown in local time.

use std::fmt;
use std::path::{Path, PathBuf};

use folder_lookup::core::contract::{
    ChangeKind, CompareRequest, CompareResult, CompareRow, CoreError, NodeKind, ScanMode,
    VersionInfo, KEPT_VERSIONS,
};
use iced::widget::scrollable::Viewport;
use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, pick_list, row, scrollable, text, Space};
use iced::{Alignment, Element, Length};

use super::dialogs::tip;
use super::filter_bar::{menu_style, unit_style};
use super::results::{format_date_time_seconds, unix_secs};
use super::theme::{self, Btn, Fill, Tokens, Tone};
use super::{number, size};

const ROW_H: f32 = 34.0;
/// Height assumed for the list before the first scroll event reports the real one.
const ASSUMED_VIEW_H: f32 = 1400.0;
const BAR_HALF: f32 = 70.0;

/// One entry of a version list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// Position in `State::versions` (newest first).
    index: usize,
    label: String,
}

impl fmt::Display for Pick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Changed,
    New,
    Removed,
}

impl Filter {
    const ALL: [Filter; 4] = [Self::All, Self::Changed, Self::New, Self::Removed];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Changed => "Changed",
            Self::New => "New",
            Self::Removed => "Removed",
        }
    }

    fn accepts(self, row: &CompareRow) -> bool {
        match self {
            Self::All => true,
            Self::Changed => row.change == ChangeKind::Changed,
            Self::New => row.change == ChangeKind::New,
            Self::Removed => row.change == ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Older(Pick),
    Newer(Pick),
    Show(Filter),
    Back,
    ScanAgain,
    Scrolled(Viewport),
}

/// What the app must do after a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Back to the results screen.
    Back,
    /// Scan this path again as a full scan (only complete full scans are saved, AC-10.1).
    Scan {
        path: PathBuf,
        mode: ScanMode,
    },
    /// Compare these versions off the UI thread; the answer comes back with this token.
    Compare {
        request: CompareRequest,
        token: u64,
    },
}

enum Phase {
    /// Reading the list of saved versions.
    Loading,
    Failed(String),
    Ready,
}

pub struct State {
    path: PathBuf,
    mode: ScanMode,
    phase: Phase,
    /// Newest first.
    versions: Vec<VersionInfo>,
    newer: usize,
    older: usize,
    result: Option<CompareResult>,
    computing: bool,
    compare_error: Option<String>,
    token: u64,
    filter: Filter,
    /// Indexes into `result.rows`, biggest change first, after the filter.
    shown: Vec<usize>,
    scroll_y: f32,
    view_h: f32,
}

impl State {
    pub fn new(path: PathBuf, mode: ScanMode) -> Self {
        Self {
            path,
            mode,
            phase: Phase::Loading,
            versions: Vec::new(),
            newer: 0,
            older: 1,
            result: None,
            computing: false,
            compare_error: None,
            token: 0,
            filter: Filter::All,
            shown: Vec::new(),
            scroll_y: 0.0,
            view_h: ASSUMED_VIEW_H,
        }
    }

    /// The list of saved versions arrived. Starts the first comparison when there are two.
    pub fn versions_loaded(
        &mut self,
        path: &Path,
        versions: Result<Vec<VersionInfo>, CoreError>,
    ) -> Action {
        if path != self.path {
            return Action::None;
        }
        match versions {
            Err(e) => {
                self.phase = Phase::Failed(e.to_string());
                Action::None
            }
            Ok(mut versions) => {
                versions.sort_by(|a, b| b.taken_at.cmp(&a.taken_at).then(b.id.cmp(&a.id)));
                self.versions = versions;
                self.phase = Phase::Ready;
                self.newer = 0;
                self.older = 1;
                if self.versions.len() >= 2 {
                    self.request()
                } else {
                    Action::None
                }
            }
        }
    }

    /// The comparison arrived. An answer to an older request is dropped.
    pub fn compared(&mut self, token: u64, result: Result<CompareResult, CoreError>) {
        if token != self.token {
            return;
        }
        self.computing = false;
        match result {
            Ok(r) => {
                self.compare_error = None;
                self.result = Some(r);
                self.scroll_y = 0.0;
                self.rebuild();
            }
            Err(e) => {
                self.compare_error = Some(e.to_string());
                self.result = None;
                self.shown.clear();
            }
        }
    }

    fn request(&mut self) -> Action {
        self.token += 1;
        self.computing = true;
        Action::Compare {
            request: CompareRequest {
                path: self.path.clone(),
                older: self.versions[self.older].id,
                newer: self.versions[self.newer].id,
            },
            token: self.token,
        }
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::Back => return Action::Back,
            Message::ScanAgain => {
                return Action::Scan {
                    path: self.path.clone(),
                    mode: self.mode,
                }
            }
            Message::Older(p) if p.index > self.newer && p.index != self.older => {
                self.older = p.index;
                return self.request();
            }
            Message::Newer(p) if p.index < self.older && p.index != self.newer => {
                self.newer = p.index;
                return self.request();
            }
            Message::Older(_) | Message::Newer(_) => {}
            Message::Show(filter) => {
                self.filter = filter;
                self.scroll_y = 0.0;
                self.rebuild();
            }
            Message::Scrolled(v) => {
                self.scroll_y = v.absolute_offset().y;
                self.view_h = v.bounds().height;
            }
        }
        Action::None
    }

    fn rebuild(&mut self) {
        let Some(result) = &self.result else {
            self.shown.clear();
            return;
        };
        let mut shown: Vec<usize> = (0..result.rows.len())
            .filter(|&i| self.filter.accepts(&result.rows[i]))
            .collect();
        shown.sort_by(|&a, &b| {
            let (ra, rb) = (&result.rows[a], &result.rows[b]);
            rb.delta
                .unsigned_abs()
                .cmp(&ra.delta.unsigned_abs())
                .then_with(|| ra.path.cmp(&rb.path))
        });
        self.shown = shown;
    }

    fn count(&self, change: ChangeKind) -> usize {
        self.result
            .as_ref()
            .map_or(0, |r| r.rows.iter().filter(|x| x.change == change).count())
    }

    fn pick(&self, index: usize) -> Pick {
        Pick {
            index,
            label: version_label(&self.versions[index]),
        }
    }

    // -----------------------------------------------------------------------------------
    // View
    // -----------------------------------------------------------------------------------

    pub fn view<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let mut page = column![self.head(t)].spacing(14);
        match &self.phase {
            Phase::Loading => {
                page = page.push(text("Reading the saved versions...").color(t.ink_2));
            }
            Phase::Failed(e) => {
                page = page.push(note_box(
                    t,
                    Tone::Bad,
                    "The saved versions could not be read.",
                    e,
                ));
            }
            Phase::Ready if self.versions.len() < 2 => page = page.push(self.too_few(t)),
            Phase::Ready => {
                page = page.push(self.pickers(t));
                page = page.push(self.body(t));
            }
        }
        container(page)
            .padding([16, 20])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::area(t, Fill::Ground))
            .into()
    }

    fn head<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let n = self.versions.len();
        let sub = match (&self.phase, n) {
            (Phase::Ready, 0) => "No saved versions".to_string(),
            (Phase::Ready, 1) => {
                format!("1 saved version, from {}", version_label(&self.versions[0]))
            }
            (Phase::Ready, n) if n >= KEPT_VERSIONS => format!(
                "{n} saved versions. The next complete full scan replaces the oldest, from {}.",
                version_label(&self.versions[n - 1])
            ),
            (Phase::Ready, n) => format!("{n} saved versions."),
            _ => String::new(),
        };
        row![
            column![
                text(format!("Compare {}", self.path.display()))
                    .font(theme::DISPLAY_BOLD)
                    .size(24)
                    .wrapping(Wrapping::None),
                text(sub).size(14).color(t.ink_2),
            ]
            .spacing(3)
            .width(Length::Fill),
            button(text("Back to results").size(14).wrapping(Wrapping::None))
                .padding([6, 13])
                .style(theme::button_style(t, Btn::Normal))
                .on_press(Message::Back),
        ]
        .spacing(16)
        .align_y(Alignment::Center)
        .into()
    }

    /// The state with fewer than two versions (AC-10.1, 10.2).
    fn too_few<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        container(
            column![
                text("Nothing to compare yet")
                    .font(theme::BODY_BOLD)
                    .size(16),
                text(format!(
                    "Comparing needs two saved versions of the same folder. Scan {} again \
                     later, then come back here.",
                    self.path.display()
                )),
                text("Only complete full scans are saved. Quick and partial scans are not.")
                    .color(t.ink_2),
                button(
                    text(format!("Scan {} again", self.path.display()))
                        .size(14)
                        .wrapping(Wrapping::None)
                )
                .padding([7, 15])
                .style(theme::button_style(t, Btn::Main))
                .on_press(Message::ScanAgain),
            ]
            .spacing(10),
        )
        .padding(22)
        .width(Length::Fill)
        .style(theme::card(t))
        .into()
    }

    fn pickers<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        // Only choices that keep "older" really older than "newer".
        let older: Vec<Pick> = (self.newer + 1..self.versions.len())
            .map(|i| self.pick(i))
            .collect();
        let newer: Vec<Pick> = (0..self.older).map(|i| self.pick(i)).collect();
        let list = |options: Vec<Pick>, selected: Pick, on: fn(Pick) -> Message| {
            pick_list(options, Some(selected), on)
                .padding([6, 8])
                .text_size(14)
                .width(220)
                .style(unit_style(t))
                .menu_style(menu_style(t))
        };
        row![
            column![
                text("Older").size(12.5).color(t.ink_2),
                list(older, self.pick(self.older), Message::Older)
            ]
            .spacing(3),
            column![
                text("Newer").size(12.5).color(t.ink_2),
                list(newer, self.pick(self.newer), Message::Newer)
            ]
            .spacing(3),
        ]
        .spacing(16)
        .align_y(Alignment::End)
        .into()
    }

    fn body<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        if let Some(e) = &self.compare_error {
            return note_box(t, Tone::Bad, "These versions could not be compared.", e);
        }
        let Some(result) = &self.result else {
            return text("Comparing...").color(t.ink_2).into();
        };
        if result.rows.is_empty() {
            return container(
                column![
                    text("No differences").font(theme::BODY_BOLD).size(16),
                    text(
                        "Every file and folder has the same size in both versions, and nothing \
                         was added or removed."
                    ),
                ]
                .spacing(6),
            )
            .padding(22)
            .width(Length::Fill)
            .style(theme::card(t))
            .into();
        }
        let facts = row![
            fact(t, "Total change", signed(result.total_delta)),
            fact(t, "Older", size(result.older.total_size)),
            fact(t, "Newer", size(result.newer.total_size)),
            fact(t, "New items", number(self.count(ChangeKind::New) as u64)),
            fact(
                t,
                "Removed items",
                number(self.count(ChangeKind::Removed) as u64)
            ),
        ]
        .spacing(28);
        let mut seg = row![].spacing(0);
        for f in Filter::ALL {
            let n = match f {
                Filter::All => result.rows.len(),
                Filter::Changed => self.count(ChangeKind::Changed),
                Filter::New => self.count(ChangeKind::New),
                Filter::Removed => self.count(ChangeKind::Removed),
            };
            seg = seg.push(
                button(
                    text(format!("{} ({})", f.label(), number(n as u64)))
                        .size(14)
                        .wrapping(Wrapping::None),
                )
                .padding([6, 12])
                .style(theme::button_style(
                    t,
                    if f == self.filter {
                        Btn::Main
                    } else {
                        Btn::Normal
                    },
                ))
                .on_press(Message::Show(f)),
            );
        }
        let top = row![facts, Space::new().width(Length::Fill), seg]
            .align_y(Alignment::Center)
            .spacing(16);
        let mut out = column![top, self.table_head(t)].spacing(10);
        if self.shown.is_empty() {
            out =
                out.push(text("No items of this kind between these two versions.").color(t.ink_2));
        } else {
            out = out.push(self.list(t, result));
        }
        if self.computing {
            out = out.push(text("Comparing...").color(t.ink_2));
        }
        out.height(Length::Fill).into()
    }

    fn table_head<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let cell = |s: &'static str, w: Length, right: bool| {
            let c = container(text(s).size(12.5).color(t.ink_2).wrapping(Wrapping::None)).width(w);
            if right {
                c.align_x(iced::alignment::Horizontal::Right)
            } else {
                c
            }
        };
        container(
            row![
                cell("Name", Length::Fill, false),
                cell("Result", Length::Fixed(80.0), false),
                cell("Older", Length::Fixed(96.0), true),
                cell("Newer", Length::Fixed(96.0), true),
                cell("Change", Length::Fixed(110.0), true),
                cell(
                    "Smaller  /  Larger",
                    Length::Fixed(BAR_HALF * 2.0 + 12.0),
                    false
                ),
            ]
            .spacing(14)
            .padding([0, 10]),
        )
        .padding([6, 0])
        .style(theme::rule(t.line))
        .into()
    }

    /// Builds only the rows near the scroll position; spacers stand in for the rest.
    fn list<'a>(&'a self, t: Tokens, result: &'a CompareResult) -> Element<'a, Message> {
        let total = self.shown.len();
        let first = ((self.scroll_y / ROW_H) as usize).min(total.saturating_sub(1));
        let count = (self.view_h / ROW_H).ceil() as usize + 3;
        let last = (first + count).min(total);
        let biggest = self
            .shown
            .iter()
            .map(|&i| result.rows[i].delta.unsigned_abs())
            .max()
            .unwrap_or(1)
            .max(1);
        let mut rows = column![Space::new().height(first as f32 * ROW_H)];
        for &i in &self.shown[first..last] {
            rows = rows.push(self.row_view(t, &result.rows[i], biggest));
        }
        rows = rows.push(Space::new().height((total - last) as f32 * ROW_H));
        scrollable(rows)
            .on_scroll(Message::Scrolled)
            .height(Length::Fill)
            .into()
    }

    fn row_view<'a>(&'a self, t: Tokens, r: &'a CompareRow, biggest: u64) -> Element<'a, Message> {
        let (name, folder) = split_path(&self.path, &r.path);
        let icon = match r.kind {
            NodeKind::Folder => "\u{25B8}",
            _ => " ",
        };
        let mut label = row![
            text(icon).color(t.ink_3),
            text(name.clone()).wrapping(Wrapping::None)
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if !folder.is_empty() {
            label = label.push(
                text(super::results::shorten_start(&folder, 44))
                    .size(12.5)
                    .color(t.ink_3)
                    .wrapping(Wrapping::None),
            );
        }
        let name_cell = container(tip(t, label, r.path.clone()))
            .width(Length::Fill)
            .clip(true);
        let (word, tone) = match (r.change, r.delta) {
            (ChangeKind::New, _) => ("New", Some(Tone::Good)),
            (ChangeKind::Removed, _) => ("Removed", Some(Tone::Bad)),
            (_, d) if d > 0 => ("Grew", None),
            (_, d) if d < 0 => ("Shrank", None),
            _ => ("Same", None),
        };
        let result_cell: Element<'a, Message> = match tone {
            Some(tone) => container(text(word).size(12).wrapping(Wrapping::None))
                .padding([1, 7])
                .style(theme::toned(t, tone, 3.0))
                .into(),
            None => text(word).size(13.5).color(t.ink_2).into(),
        };
        let right = |s: String, w: f32| {
            container(text(s).size(13.5).wrapping(Wrapping::None))
                .width(w)
                .align_x(iced::alignment::Horizontal::Right)
        };
        let old = r.old_size.map_or("-".to_string(), size);
        let new = r.new_size.map_or("-".to_string(), size);
        container(
            row![
                name_cell,
                container(result_cell).width(80),
                right(old, 96.0),
                right(new, 96.0),
                right(signed(r.delta), 110.0),
                delta_bar(t, r.delta, biggest),
            ]
            .spacing(14)
            .align_y(Alignment::Center),
        )
        .padding([0, 10])
        .height(ROW_H)
        .center_y(ROW_H)
        .style(theme::rule(t.surface))
        .into()
    }
}

/// A centred bar: smaller to the left, larger to the right.
fn delta_bar<'a>(t: Tokens, delta: i64, biggest: u64) -> Element<'a, Message> {
    use iced::alignment::Horizontal;
    let w = ((delta.unsigned_abs() as f64 / biggest as f64 * f64::from(BAR_HALF)) as f32).max(1.0);
    let half = |color: Option<iced::Color>, align: Horizontal| -> Element<'a, Message> {
        match color {
            Some(c) => container(
                container(Space::new())
                    .width(w)
                    .height(8)
                    .style(theme::rule(c)),
            )
            .width(BAR_HALF)
            .align_x(align)
            .into(),
            None => Space::new().width(BAR_HALF).into(),
        }
    };
    row![
        half(
            (delta < 0).then(|| t.tone(Tone::Good).ink),
            Horizontal::Right
        ),
        container(Space::new())
            .width(1)
            .height(14)
            .style(theme::rule(t.line_strong)),
        half((delta > 0).then_some(t.measure), Horizontal::Left),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn fact<'a>(t: Tokens, label: &'static str, value: String) -> Element<'a, Message> {
    column![
        text(label).size(12.5).color(t.ink_2),
        text(value).font(theme::DISPLAY).size(20),
    ]
    .spacing(1)
    .into()
}

fn note_box<'a>(t: Tokens, tone: Tone, bold: &str, rest: &str) -> Element<'a, Message> {
    container(
        column![
            text(bold.to_string()).font(theme::BODY_BOLD),
            text(rest.to_string()).size(13.5)
        ]
        .spacing(2),
    )
    .padding([9, 12])
    .width(Length::Fill)
    .style(theme::toned(t, tone, 4.0))
    .into()
}

/// `19 Dec 2026 14:05:09` (local time). Seconds are shown so two scans of one minute differ.
fn version_label(v: &VersionInfo) -> String {
    format_date_time_seconds(unix_secs(v.taken_at))
}

/// `+1.50 GB`, `\u{2212}300.00 MB` or `0 B`. The sign is part of the text, never colour alone.
fn signed(delta: i64) -> String {
    match delta {
        0 => "0 B".to_string(),
        d if d > 0 => format!("+{}", size(d.unsigned_abs())),
        d => format!("\u{2212}{}", size(d.unsigned_abs())),
    }
}

/// The item's name and the folder it is in, relative to the scanned path. The full path stays in
/// the data and the tooltip.
fn split_path(scan: &Path, full: &str) -> (String, String) {
    let path = Path::new(full);
    let name = path
        .file_name()
        .map_or_else(|| full.to_string(), |n| n.to_string_lossy().into_owned());
    let parent = path.parent().unwrap_or(Path::new(""));
    let relative = parent.strip_prefix(scan).unwrap_or(parent);
    (name, relative.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_lookup::core::contract::HistoryService;
    use folder_lookup::core::fake::FakeHistory;

    fn ready() -> (State, u64) {
        let path = PathBuf::from("scanned");
        let mut s = State::new(path.clone(), ScanMode::Normal);
        let versions = FakeHistory.versions(&path);
        let Action::Compare { request, token } = s.versions_loaded(&path, versions) else {
            panic!("expected a comparison");
        };
        let result = FakeHistory.compare(&request);
        s.compared(token, result);
        (s, token)
    }

    #[test]
    fn two_or_more_versions_start_with_newest_against_the_one_before() {
        let (s, _) = ready();
        assert_eq!((s.newer, s.older), (0, 1));
        assert!(s.versions[0].taken_at > s.versions[1].taken_at);
        assert_eq!(s.shown.len(), 3);
    }

    #[test]
    fn fewer_than_two_versions_ask_for_no_comparison() {
        let path = PathBuf::from("scanned");
        let one = FakeHistory.versions(&path).unwrap()[..1].to_vec();
        let mut s = State::new(path.clone(), ScanMode::Normal);
        assert_eq!(s.versions_loaded(&path, Ok(one)), Action::None);
        assert!(matches!(s.phase, Phase::Ready));
        let mut none = State::new(path.clone(), ScanMode::Normal);
        assert_eq!(none.versions_loaded(&path, Ok(Vec::new())), Action::None);
        assert_eq!(
            s.update(Message::ScanAgain),
            Action::Scan {
                path,
                mode: ScanMode::Normal
            }
        );
    }

    #[test]
    fn other_paths_and_old_tokens_are_ignored() {
        let (mut s, token) = ready();
        assert_eq!(
            s.versions_loaded(Path::new("elsewhere"), Ok(Vec::new())),
            Action::None
        );
        assert_eq!(s.versions.len(), 3);
        let again = s.update(Message::Older(s.pick(2)));
        let Action::Compare { token: newer, .. } = again else {
            panic!("expected a comparison");
        };
        assert_eq!(newer, token + 1);
        // The answer to the first request arrives late and is dropped.
        s.compared(token, Err(CoreError::Io("late".into())));
        assert!(s.compare_error.is_none() && s.computing);
    }

    #[test]
    fn pickers_keep_older_before_newer() {
        let (mut s, _) = ready();
        // Older cannot be picked at or after "newer".
        assert_eq!(s.update(Message::Older(s.pick(0))), Action::None);
        assert_eq!(s.older, 1);
        // Newer cannot be picked at or before "older".
        assert_eq!(s.update(Message::Newer(s.pick(2))), Action::None);
        assert_eq!(s.newer, 0);
        // Moving older back gives a new request for the right ids.
        let Action::Compare { request, .. } = s.update(Message::Older(s.pick(2))) else {
            panic!("expected a comparison");
        };
        assert_eq!(request.older, s.versions[2].id);
        assert_eq!(request.newer, s.versions[0].id);
    }

    #[test]
    fn filters_show_new_removed_and_changed_biggest_first() {
        let (mut s, _) = ready();
        let paths = |s: &State| -> Vec<String> {
            let r = s.result.as_ref().unwrap();
            s.shown.iter().map(|&i| r.rows[i].path.clone()).collect()
        };
        // Sorted by size of change: +900 MB, 1.2 GB removed, +800 MB new.
        let all = paths(&s);
        assert!(all[0].ends_with("old-backup"), "{all:?}");
        s.update(Message::Show(Filter::New));
        assert_eq!(paths(&s).len(), 1);
        assert!(paths(&s)[0].ends_with("new-build.zip"));
        s.update(Message::Show(Filter::Removed));
        assert!(paths(&s)[0].ends_with("old-backup"));
        s.update(Message::Show(Filter::Changed));
        assert!(paths(&s)[0].ends_with("projects"));
        assert_eq!(s.count(ChangeKind::New), 1);
    }

    #[test]
    fn sizes_carry_their_sign_in_text() {
        assert_eq!(signed(0), "0 B");
        assert_eq!(signed(1536), "+1.50 KB");
        assert_eq!(signed(-1536), "\u{2212}1.50 KB");
    }

    #[test]
    fn name_and_folder_are_split_relative_to_the_scan() {
        let scan = Path::new("data").join("proj");
        let full = scan
            .join("sub")
            .join("file.txt")
            .to_string_lossy()
            .into_owned();
        let (name, folder) = split_path(&scan, &full);
        assert_eq!(name, "file.txt");
        assert_eq!(folder, "sub");
        let (name, folder) = split_path(&scan, &scan.to_string_lossy());
        assert_eq!((name.as_str(), folder.as_str()), ("proj", "data"));
    }

    #[test]
    fn error_from_the_core_is_shown_not_hidden() {
        let (mut s, _) = ready();
        let Action::Compare { token, .. } = s.update(Message::Older(s.pick(2))) else {
            panic!("expected a comparison");
        };
        s.compared(token, Err(CoreError::UnknownVersion(9)));
        assert!(s
            .compare_error
            .as_deref()
            .unwrap()
            .contains("Unknown saved scan"));
        assert!(s.shown.is_empty());
    }

    #[test]
    fn two_scans_in_one_minute_have_different_labels() {
        let at = |secs: u64| VersionInfo {
            id: secs,
            path: PathBuf::from("scanned"),
            taken_at: std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_798_000_000 + secs),
            total_size: 0,
            item_count: 0,
        };
        let (a, b) = (version_label(&at(0)), version_label(&at(7)));
        assert_ne!(a, b);
        // Local time has whole-minute offsets in practice; the seconds part is the UTC seconds.
        let seconds = |label: &str| label.rsplit(':').next().unwrap().to_string();
        assert_eq!(seconds(&a).len(), 2);
        assert_eq!(seconds(&b).len(), 2);
    }
}
