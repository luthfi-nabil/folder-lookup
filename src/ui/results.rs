//! The results screen (task F4): a virtualized tree, breadcrumb, detail line, tooltips, badges,
//! banners and the empty states (AC-2.3 to 2.5, 3.5, 4.3a, 5.1, 5.2, 5.5, 5.6, 6.1 to 6.4, 7.6).
//!
//! # How 1,000,000 rows stay smooth
//!
//! * The core answers a query with a [`QueryView`]: the ordered ids of every row (4 bytes each).
//!   Nothing else about those rows is read until it is on screen.
//! * The list is not an Iced `scrollable`. The scroll position is a **row index** (`top`), so it
//!   stays exact at any length (a pixel offset would lose precision above about 16.7 million
//!   pixels, which 1,000,000 rows of 30 px would pass; plan section 8, risk 5). The mouse wheel,
//!   the keys and a slider on the right change `top`.
//! * Each frame asks the core for just the rows in `top..top + visible` and draws those widgets.
//!   The cost per frame depends on the window height, not on the size of the result.
//! * Search, sort, size filter and opening a folder make a new query. It runs off the UI thread
//!   through `QueryRunner`; a reply that is not the newest request is dropped (AC-7.4).
//!
//! The "show in file manager", "Export" and "Compare" buttons only report an [`Action`]; the app
//! runs them (F6, F7).

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

use folder_lookup::core::contract::{
    CoreError, Crumb, NodeId, NodeInfo, NodeKind, NodeStatus, PartialReason, QueryReply,
    QueryRequest, QueryRunner, QueryView, ResultState, ResultSummary, ResultsSource, Row, ScanKind,
    ScanMode, ScanResult, SizeUnit, SortDirection, SortKey,
};
use iced::alignment::Horizontal;
use iced::mouse::ScrollDelta;
use iced::widget::text::Wrapping;
use iced::widget::tooltip::Position;
use iced::widget::{
    button, column, container, mouse_area, progress_bar, responsive, row, text, tooltip,
    vertical_slider, Space,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Size, Theme};

use super::dialogs::{ExportContext, Rescan};
use super::filter_bar::{self, Change};
use super::number;
use super::theme::{self, Btn, Fill, Tokens, Tone};

/// Height of one list row in pixels.
pub const ROW_H: f32 = 30.0;
const HEADER_H: f32 = 32.0;
const SCROLLBAR_W: f32 = 14.0;
/// Rows moved by one wheel notch.
const WHEEL_ROWS: f32 = 3.0;
/// Indent per tree level.
const INDENT: f32 = 18.0;
/// Average width of one character at 13 px, used to cut long text for display.
const CHAR_W: f32 = 6.6;

#[derive(Debug, Clone)]
pub enum Message {
    Tab(usize),
    Filter(filter_bar::Message),
    SortBy(SortKey),
    Select {
        index: usize,
        id: NodeId,
    },
    Toggle(NodeId),
    Crumb(NodeId),
    Scrolled(ScrollDelta),
    /// The slider on the right: the new index of the top row.
    Slider(usize),
    ShowInFileManager,
    Export,
    Compare,
    NewScan,
    /// A banner button: start a scan of this tab's path again with these settings.
    Scan {
        kind: ScanKind,
        mode: ScanMode,
    },
}

/// What the screen asks the app to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    NewScan,
    /// Scan `path` again (rescan, "Run full scan", "Rescan in performance mode").
    Scan {
        path: PathBuf,
        kind: ScanKind,
        mode: ScanMode,
    },
    /// Show this location in the platform's file manager (AC-8.1).
    ShowInFileManager(PathBuf),
    /// Open the export dialog for the list on screen (AC-9.1).
    Export,
    /// Open the compare screen for this scanned path (AC-10.2).
    Compare {
        path: PathBuf,
        mode: ScanMode,
    },
}

/// Keys the screen understands. The app maps real key events to these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Left,
    Right,
}

/// What the detail line shows for the selected item (or the scan root when nothing is selected).
#[derive(Debug, Clone)]
struct Detail {
    info: Option<NodeInfo>,
    path: String,
    parent: Option<String>,
}

struct Tab {
    result: ScanResult,
    filter: filter_bar::State,
    sort: SortKey,
    dir: SortDirection,
    expanded: HashSet<NodeId>,
    view: Option<Arc<QueryView>>,
    runner: QueryRunner,
    tx: Sender<QueryReply>,
    rx: Receiver<QueryReply>,
    /// Id of the newest request. Replies with another id are stale and dropped.
    latest: u64,
    pending: bool,
    submitted_at: Instant,
    /// After the next reply, scroll so the selected row is visible.
    reveal: bool,
    /// Index of the first visible row.
    top: usize,
    /// Wheel movement that has not yet added up to a whole row.
    frac: f32,
    /// How many rows fit the list; written by the view, read by scrolling.
    viewport_rows: Cell<usize>,
    selected: Option<NodeId>,
    selected_index: Option<usize>,
    crumbs: Vec<Crumb>,
    detail: Detail,
    error: Option<CoreError>,
    /// How long the newest query took, for the trace and tests.
    last_query_ms: Option<f64>,
}

impl Tab {
    fn new(result: ScanResult) -> Self {
        let (tx, rx) = channel();
        let mut tab = Self {
            result,
            filter: filter_bar::State::new(),
            sort: SortKey::Name,
            dir: SortDirection::Ascending,
            expanded: HashSet::new(),
            view: None,
            runner: QueryRunner::new(),
            tx,
            rx,
            latest: 0,
            pending: false,
            submitted_at: Instant::now(),
            reveal: false,
            top: 0,
            frac: 0.0,
            viewport_rows: Cell::new(20),
            selected: None,
            selected_index: None,
            crumbs: Vec::new(),
            detail: Detail {
                info: None,
                path: String::new(),
                parent: None,
            },
            error: None,
            last_query_ms: None,
        };
        tab.refresh_detail();
        tab.submit();
        tab
    }

    fn summary(&self) -> &ResultSummary {
        &self.result.summary
    }

    fn len(&self) -> usize {
        self.view.as_ref().map_or(0, |v| v.len())
    }

    fn visible(&self) -> usize {
        self.viewport_rows.get().max(1)
    }

    fn max_top(&self) -> usize {
        self.len().saturating_sub(self.visible())
    }

    fn is_flat(&self) -> bool {
        self.filter.is_active()
    }

    /// Asks the core for the rows of the current search, sort, filter and open folders.
    fn submit(&mut self) {
        let mut request = QueryRequest::new(self.summary().root);
        request.search = self.filter.search.clone();
        request.sort = self.sort;
        request.direction = self.dir;
        request.size = self.filter.filter();
        request.expanded = self.expanded.clone();
        self.submitted_at = Instant::now();
        self.pending = true;
        self.latest = self
            .runner
            .submit(Arc::clone(&self.result.source), request, self.tx.clone());
    }

    /// Takes the newest reply, drops stale ones.
    fn poll(&mut self) {
        while let Ok(reply) = self.rx.try_recv() {
            if reply.request_id != self.latest {
                continue;
            }
            self.pending = false;
            match reply.result {
                Ok(view) => {
                    let ms = self.submitted_at.elapsed().as_secs_f64() * 1000.0;
                    self.last_query_ms = Some(ms);
                    if super::trace_enabled() {
                        eprintln!("query rows={} in {ms:.1} ms", view.len());
                    }
                    self.error = None;
                    self.install(view);
                }
                Err(CoreError::Cancelled) => {}
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn install(&mut self, view: QueryView) {
        self.selected_index = self
            .selected
            .and_then(|id| view.ids.iter().position(|&i| i == id));
        self.view = Some(Arc::new(view));
        if self.reveal {
            self.reveal = false;
            match self.selected_index {
                Some(i) => self.center_on(i),
                None => self.top = 0,
            }
        }
        self.top = self.top.min(self.max_top());
    }

    fn center_on(&mut self, index: usize) {
        self.top = index.saturating_sub(self.visible() / 2).min(self.max_top());
    }

    fn ensure_visible(&mut self, index: usize) {
        let vis = self.visible();
        if index < self.top {
            self.top = index;
        } else if index >= self.top + vis {
            self.top = index + 1 - vis;
        }
        self.top = self.top.min(self.max_top());
    }

    fn scroll(&mut self, delta: ScrollDelta) {
        let rows = match delta {
            ScrollDelta::Lines { y, .. } => -y * WHEEL_ROWS,
            ScrollDelta::Pixels { y, .. } => -y / ROW_H,
        };
        let (top, frac) = scrolled(self.top, self.frac, rows, self.max_top());
        self.top = top;
        self.frac = frac;
    }

    fn refresh_detail(&mut self) {
        let source = &self.result.source;
        let summary = self.result.summary.clone();
        let id = self.selected.unwrap_or(summary.root);
        let info = source.node(id);
        self.crumbs = source.breadcrumb(id);
        let path = if self.selected.is_some() {
            source
                .full_path(id)
                .unwrap_or_else(|| summary.path.display().to_string())
        } else {
            summary.path.display().to_string()
        };
        let parent = info
            .as_ref()
            .and_then(|i| i.parent)
            .and_then(|p| source.full_path(p));
        self.detail = Detail { info, path, parent };
    }

    fn select(&mut self, index: Option<usize>, id: NodeId) {
        self.selected = Some(id);
        self.selected_index = index;
        self.refresh_detail();
    }

    fn requery(&mut self, reveal: bool) {
        self.reveal = reveal;
        self.submit();
    }

    fn toggle(&mut self, id: NodeId) {
        if self.is_flat() {
            return;
        }
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
        self.requery(false);
    }

    fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.dir = match self.dir {
                SortDirection::Ascending => SortDirection::Descending,
                SortDirection::Descending => SortDirection::Ascending,
            };
        } else {
            self.sort = key;
            self.dir = if key == SortKey::Name {
                SortDirection::Ascending
            } else {
                SortDirection::Descending
            };
        }
        self.requery(true);
    }

    /// Breadcrumb click: select that folder, and in tree mode open its parents and show it.
    fn goto(&mut self, id: NodeId) {
        let root = self.summary().root;
        if !self.is_flat() {
            for crumb in self.result.source.breadcrumb(id) {
                if crumb.id != id && crumb.id != root {
                    self.expanded.insert(crumb.id);
                }
            }
        }
        if id == root {
            self.selected = None;
            self.selected_index = None;
            self.refresh_detail();
            self.top = 0;
            return;
        }
        self.select(None, id);
        self.requery(true);
    }

    fn row_at(&self, index: usize) -> Option<Row> {
        let view = self.view.as_ref()?;
        self.result
            .source
            .rows(view, index..index + 1)
            .into_iter()
            .next()
    }

    fn key(&mut self, key: Key) {
        let len = self.len();
        if len == 0 {
            return;
        }
        let vis = self.visible();
        let current = self.selected_index;
        let target = match key {
            Key::Up => Some(current.map_or(self.top, |i| i.saturating_sub(1))),
            Key::Down => Some(current.map_or(self.top, |i| (i + 1).min(len - 1))),
            Key::PageUp => Some(current.unwrap_or(self.top).saturating_sub(vis)),
            Key::PageDown => Some((current.unwrap_or(self.top) + vis).min(len - 1)),
            Key::Home => Some(0),
            Key::End => Some(len - 1),
            Key::Right => {
                let Some(i) = current else { return };
                let row = self.row_at(i);
                match row {
                    Some(r) if !self.is_flat() && r.has_children && !r.expanded => {
                        self.toggle(r.info.id);
                        return;
                    }
                    Some(r) if r.expanded => Some((i + 1).min(len - 1)),
                    _ => None,
                }
            }
            Key::Left => {
                let Some(i) = current else { return };
                let row = self.row_at(i);
                match row {
                    Some(r) if r.expanded && !self.is_flat() => {
                        self.toggle(r.info.id);
                        return;
                    }
                    Some(r) if !self.is_flat() => {
                        // To the parent folder, if it is in the list.
                        let parent = r.info.parent;
                        parent.and_then(|p| {
                            self.view
                                .as_ref()
                                .and_then(|v| v.ids[..i].iter().rposition(|&x| x == p))
                        })
                    }
                    _ => None,
                }
            }
        };
        if let Some(index) = target {
            if let Some(row) = self.row_at(index) {
                self.select(Some(index), row.info.id);
                self.ensure_visible(index);
            }
        }
    }
}

/// Moves a scroll position by `rows` (a fraction is carried over). Pure, so it can be tested.
fn scrolled(top: usize, frac: f32, rows: f32, max_top: usize) -> (usize, f32) {
    let total = frac + rows;
    let whole = total.trunc();
    let new_frac = total - whole;
    let moved = (top as i64 + whole as i64).clamp(0, max_top as i64) as usize;
    // At either end the carried fraction would only add a delay on the way back.
    if moved == 0 || moved == max_top {
        (moved, 0.0)
    } else {
        (moved, new_frac)
    }
}

/// A result to export, and the other scanned start points of its queue (path, whole drive).
pub type ExportSource = (Arc<dyn ResultsSource>, Vec<(PathBuf, bool)>);

/// All results of one scan run, one tab each.
pub struct State {
    tabs: Vec<Tab>,
    active: usize,
}

impl State {
    pub fn new(results: Vec<ScanResult>) -> Self {
        Self {
            tabs: results.into_iter().map(Tab::new).collect(),
            active: 0,
        }
    }

    /// True while a query is running, so the app keeps its poll timer on.
    pub fn pending(&self) -> bool {
        self.tabs.iter().any(|t| t.pending)
    }

    /// Reads waiting query replies. Call it from a short timer while [`State::pending`].
    pub fn poll(&mut self) {
        for tab in &mut self.tabs {
            tab.poll();
        }
    }

    /// Waits (polling) until no query is running, or `limit` has passed. For the demo and tests.
    pub fn wait_idle(&mut self, limit: std::time::Duration) {
        let start = Instant::now();
        while self.pending() && start.elapsed() < limit {
            self.poll();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// `(rows in the list, index of the top row, query milliseconds)`, for the demo report.
    pub fn list_facts(&self) -> (usize, usize, Option<f64>) {
        self.tabs
            .get(self.active)
            .map_or((0, 0, None), |t| (t.len(), t.top, t.last_query_ms))
    }

    pub fn key(&mut self, key: Key) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.key(key);
        }
    }

    /// The size filter boxes, for F8 to save (AC-7.5).
    pub fn saved_filter(&self) -> Option<(String, SizeUnit, String, SizeUnit)> {
        self.tabs.get(self.active).map(|t| t.filter.saved())
    }

    /// Puts a saved size filter into every tab (AC-7.5; F8 calls this after loading settings).
    pub fn restore_filter(&mut self, min: &str, min_unit: SizeUnit, max: &str, max_unit: SizeUnit) {
        for tab in &mut self.tabs {
            tab.filter.restore(min, min_unit, max, max_unit);
            tab.requery(false);
        }
    }

    /// Memory held by the results on screen, for the 4 GB cap of the next scan (I4).
    pub fn memory_bytes(&self) -> u64 {
        self.tabs
            .iter()
            .map(|t| t.result.source.memory_bytes())
            .fold(0, u64::saturating_add)
    }

    /// What the export dialog needs to know about the list on screen (AC-9.1, 9.1a).
    pub fn export_context(&self) -> Option<ExportContext> {
        let tab = self.tabs.get(self.active)?;
        let s = tab.summary();
        let mut query = QueryRequest::new(s.root);
        query.search = tab.filter.search.clone();
        query.sort = tab.sort;
        query.direction = tab.dir;
        query.size = tab.filter.filter();
        query.expanded = tab.expanded.clone();
        Some(ExportContext {
            scan_path: s.path.clone(),
            whole_drive: s.whole_drive,
            approximate: s.approximate,
            query,
            visible_rows: tab.len() as u64,
            // Every entry is a row, links too (the summary counts files and folders only).
            total_rows: tab
                .result
                .source
                .node(s.root)
                .map_or(s.file_count + s.folder_count, |n| n.item_count + 1),
            filtered: tab.is_flat(),
        })
    }

    /// The result behind the active tab, for the real export, plus the other scanned start points
    /// of the queue (path and whole-drive flag): the CSV may not go into any of them (AC-9.5).
    pub fn export_source(&self) -> Option<ExportSource> {
        let tab = self.tabs.get(self.active)?;
        let others = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.active)
            .map(|(_, t)| (t.summary().path.clone(), t.summary().whole_drive))
            .collect();
        Some((Arc::clone(&tab.result.source), others))
    }

    /// The scan behind the active tab, for the "no longer there" message (AC-8.3).
    pub fn active_scan(&self) -> Option<Rescan> {
        let s = self.tabs.get(self.active)?.summary();
        Some(Rescan {
            path: s.path.clone(),
            kind: s.scan_kind,
            mode: s.mode,
            taken_at: s.taken_at,
        })
    }

    pub fn update(&mut self, message: Message) -> Action {
        if let Message::Tab(i) = message {
            if i < self.tabs.len() {
                self.active = i;
            }
            return Action::None;
        }
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return Action::None;
        };
        match message {
            Message::Tab(_) => {}
            Message::Filter(m) => {
                if tab.filter.update(m) == Change::Query {
                    tab.requery(true);
                }
            }
            Message::SortBy(key) => tab.set_sort(key),
            Message::Select { index, id } => tab.select(Some(index), id),
            Message::Toggle(id) => tab.toggle(id),
            Message::Crumb(id) => tab.goto(id),
            Message::Scrolled(delta) => tab.scroll(delta),
            Message::Slider(top) => {
                tab.top = top.min(tab.max_top());
                tab.frac = 0.0;
            }
            Message::ShowInFileManager => {
                return Action::ShowInFileManager(PathBuf::from(tab.detail.path.clone()));
            }
            Message::Export => return Action::Export,
            Message::Compare => {
                return Action::Compare {
                    path: tab.summary().path.clone(),
                    mode: tab.summary().mode,
                };
            }
            Message::NewScan => return Action::NewScan,
            Message::Scan { kind, mode } => {
                return Action::Scan {
                    path: tab.summary().path.clone(),
                    kind,
                    mode,
                };
            }
        }
        Action::None
    }

    // -----------------------------------------------------------------------------------
    // View
    // -----------------------------------------------------------------------------------

    pub fn view<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let Some(tab) = self.tabs.get(self.active) else {
            return container(text("No results.")).padding(32).into();
        };
        let mut page = column![].width(Length::Fill).height(Length::Fill);
        if self.tabs.len() > 1 {
            page = page.push(self.tab_strip(t));
        }
        for b in banners(t, tab) {
            page = page.push(b);
        }
        page = page.push(header(t, tab));
        page = page.push(tools(t, tab));
        page = page.push(crumb_bar(t, tab));
        page = page.push(grid(t, tab));
        page = page.push(detail_line(t, tab));
        container(page)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::area(t, Fill::Ground))
            .into()
    }

    fn tab_strip<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let mut strip = row![].spacing(2).padding([6, 20]);
        for (i, tab) in self.tabs.iter().enumerate() {
            let s = tab.summary();
            let mut label = row![text(s.path.display().to_string()).size(13.5)]
                .spacing(8)
                .align_y(Alignment::Center);
            if matches!(s.state, ResultState::Partial(_)) {
                label = label.push(badge(t, "Partial", Tone::Warn));
            }
            let active = i == self.active;
            strip = strip.push(
                button(label)
                    .padding([7, 14])
                    .style(move |_, status| {
                        let hovered = matches!(status, button::Status::Hovered);
                        button::Style {
                            background: Some(Background::Color(if active {
                                t.ground
                            } else if hovered {
                                t.accent_soft
                            } else {
                                t.sunken
                            })),
                            text_color: t.ink,
                            border: Border {
                                color: if active { t.line } else { Color::TRANSPARENT },
                                width: 1.0,
                                radius: 3.0.into(),
                            },
                            ..button::Style::default()
                        }
                    })
                    .on_press(Message::Tab(i)),
            );
        }
        container(strip)
            .width(Length::Fill)
            .style(theme::area(t, Fill::Ground))
            .into()
    }
}

// ---------------------------------------------------------------------------------------
// Banners, header, tools
// ---------------------------------------------------------------------------------------

/// A small tagged label; always carries text, never colour alone.
fn badge<'a>(t: Tokens, label: &str, tone: Tone) -> Element<'a, Message> {
    container(text(label.to_string()).size(12).wrapping(Wrapping::None))
        .padding([1, 7])
        .style(theme::toned(t, tone, 3.0))
        .into()
}

fn banner<'a>(
    t: Tokens,
    tone: Tone,
    icon: &'static str,
    bold: &str,
    rest: &str,
    action: Option<(String, Message, bool)>,
) -> Element<'a, Message> {
    let mut r = row![
        text(icon),
        column![
            text(bold.to_string()).font(theme::BODY_BOLD),
            text(rest.to_string())
        ]
        .spacing(2)
        .width(Length::Fill),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if let Some((label, message, main)) = action {
        r = r.push(
            button(text(label).size(14).wrapping(Wrapping::None))
                .padding([6, 13])
                .style(theme::button_style(
                    t,
                    if main { Btn::Main } else { Btn::Normal },
                ))
                .on_press(message),
        );
    }
    container(r)
        .padding([9, 20])
        .width(Length::Fill)
        .style(theme::toned(t, tone, 0.0))
        .into()
}

/// Banners above the list: errors, approximate and partial results (AC-2.3, 2.4, 3.5, 4.3a, 11.1).
fn banners<'a>(t: Tokens, tab: &Tab) -> Vec<Element<'a, Message>> {
    let s = tab.summary();
    let mut out = Vec::new();
    if let Some(e) = &tab.error {
        out.push(banner(
            t,
            Tone::Bad,
            "\u{26A0}",
            "The list could not be read.",
            &e.to_string(),
            None,
        ));
    }
    if s.approximate {
        out.push(banner(
            t,
            Tone::Note,
            "\u{2139}",
            "These sizes are approximate.",
            "A quick scan gives approximate sizes and has no item limit. A full scan gives \
             exact sizes.",
            Some((
                "Run full scan".to_string(),
                Message::Scan {
                    kind: ScanKind::Full,
                    mode: s.mode,
                },
                true,
            )),
        ));
    }
    if let Some(text) = coverage_text(s) {
        out.push(banner(
            t,
            Tone::Note,
            "\u{2139}",
            "Some folders are not in these totals.",
            &text,
            None,
        ));
    }
    if let ResultState::Partial(reason) = s.state {
        let again = Message::Scan {
            kind: s.scan_kind,
            mode: s.mode,
        };
        let drive = s.path.display().to_string();
        out.push(match reason {
            PartialReason::Cancelled => banner(
                t,
                Tone::Warn,
                "\u{26A0}",
                "You cancelled this scan.",
                "Folders that were not reached are missing, so totals are too low.",
                Some(("Scan again".to_string(), again, false)),
            ),
            PartialReason::NormalModeLimit => banner(
                t,
                Tone::Warn,
                "\u{26A0}",
                "Normal mode stopped at 500,000 files and folders.",
                "Performance mode has no limit, but uses more of your computer while it runs.",
                Some((
                    "Rescan in performance mode".to_string(),
                    Message::Scan {
                        kind: ScanKind::Full,
                        mode: ScanMode::Performance,
                    },
                    true,
                )),
            ),
            PartialReason::MemoryLimit => banner(
                t,
                Tone::Warn,
                "\u{26A0}",
                "The scan stopped at its 4 GB memory limit.",
                "What it found is kept. To see the rest, scan smaller folders one at a time.",
                Some(("Choose folders".to_string(), Message::NewScan, false)),
            ),
            PartialReason::Disconnected => banner(
                t,
                Tone::Warn,
                "\u{26A0}",
                &format!("{drive} was disconnected during the scan."),
                "Reconnect it and scan again to get the rest.",
                Some((format!("Scan {drive} again"), again, false)),
            ),
        });
    }
    out
}

/// What was left out of the totals, from the counts in the summary (AC-2.3, AC-5.1, 5.5).
/// `None` when every folder was read.
pub fn coverage_text(s: &ResultSummary) -> Option<String> {
    let folders = |n: u64| format!("{} folder{}", number(n), if n == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    if s.no_access_count > 0 {
        parts.push(format!(
            "{} could not be read (\"No access\") and {} not counted.",
            folders(s.no_access_count),
            if s.no_access_count == 1 { "is" } else { "are" }
        ));
    }
    if s.skipped_count > 0 {
        parts.push(format!(
            "{} {} skipped on purpose (protected, cloud or a loop) and {} not counted.",
            folders(s.skipped_count),
            if s.skipped_count == 1 { "was" } else { "were" },
            if s.skipped_count == 1 { "is" } else { "are" }
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn header<'a>(t: Tokens, tab: &Tab) -> Element<'a, Message> {
    let s = tab.summary();
    let mut title = row![text(s.path.display().to_string())
        .font(theme::DISPLAY_BOLD)
        .size(24)
        .wrapping(Wrapping::None)]
    .spacing(10)
    .align_y(Alignment::Center);
    if s.approximate {
        title = title.push(badge(t, "Quick scan - approximate", Tone::Note));
    }
    if let ResultState::Partial(reason) = s.state {
        let label = reason.label();
        let shown = format!("P{}", &label[1..]);
        title = title.push(badge(t, &shown, Tone::Warn));
    }
    let meta = format!(
        "{} scan in {} mode, {}, took {}",
        match s.scan_kind {
            ScanKind::Full => "Full",
            ScanKind::Quick => "Quick",
        },
        super::mode_word(s.mode),
        format_date_time(unix_secs(s.taken_at)),
        duration_words(s.elapsed.as_secs()),
    );
    let items = s.file_count + s.folder_count;
    container(
        row![
            column![title, text(meta).size(14).color(t.ink_2)]
                .spacing(3)
                .width(Length::Fill),
            column![
                text(format_size(s.total_size, s.approximate))
                    .font(theme::DISPLAY)
                    .size(30),
                text(format!("{} items", number(items)))
                    .size(12.5)
                    .color(t.ink_2),
            ]
            .align_x(Alignment::End),
        ]
        .spacing(18)
        .align_y(Alignment::Center),
    )
    .padding([14, 20])
    .width(Length::Fill)
    .into()
}

fn tools<'a>(t: Tokens, tab: &'a Tab) -> Element<'a, Message> {
    let acts = row![
        small_button(t, "Export", Message::Export),
        small_button(t, "Compare", Message::Compare),
        small_button(t, "New scan", Message::NewScan),
        small_button(
            t,
            "Rescan",
            Message::Scan {
                kind: tab.summary().scan_kind,
                mode: tab.summary().mode,
            }
        ),
    ]
    .spacing(8);
    let mut bar = column![row![
        tab.filter.view(t).map(Message::Filter),
        Space::new().width(Length::Fill),
        acts,
    ]
    .spacing(18)
    .align_y(Alignment::Start)]
    .spacing(6);
    if let Some(range) = tab.filter.restored_hint() {
        bar = bar.push(
            row![
                text(format!("Size filter on: {range}. The list is filtered."))
                    .size(13)
                    .color(t.tone(Tone::Note).ink),
                small_button(t, "Clear", Message::Filter(filter_bar::Message::ClearSize)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        );
    }
    container(bar)
        .padding(iced::Padding {
            top: 0.0,
            right: 20.0,
            bottom: 10.0,
            left: 20.0,
        })
        .width(Length::Fill)
        .into()
}

fn small_button<'a>(t: Tokens, label: &str, message: Message) -> Element<'a, Message> {
    button(text(label.to_string()).size(14).wrapping(Wrapping::None))
        .padding([6, 13])
        .style(theme::button_style(t, Btn::Normal))
        .on_press(message)
        .into()
}

/// Breadcrumb of the selected item (AC-6.2). Long chains show the first step, "...", and the
/// last three steps.
fn crumb_bar<'a>(t: Tokens, tab: &Tab) -> Element<'a, Message> {
    let n = tab.crumbs.len();
    let mut bar = row![].spacing(2).align_y(Alignment::Center);
    for (i, crumb) in tab.crumbs.iter().enumerate() {
        if n > 6 && i > 0 && i < n - 3 {
            if i == 1 {
                bar = bar.push(text("\u{203A}").color(t.ink_3));
                bar = bar.push(text("\u{2026}").color(t.ink_2));
            }
            continue;
        }
        if i > 0 {
            bar = bar.push(text("\u{203A}").color(t.ink_3));
        }
        let last = i + 1 == n;
        let name = if last {
            text(shorten_end(&crumb.name, 40))
                .font(theme::BODY_BOLD)
                .size(13.5)
        } else {
            text(shorten_end(&crumb.name, 32))
                .size(13.5)
                .color(t.accent)
        };
        let b = button(name.wrapping(Wrapping::None))
            .padding([3, 6])
            .style(theme::button_style(t, Btn::Quiet))
            .on_press(Message::Crumb(crumb.id));
        bar = bar.push(tip(
            t,
            b,
            crumb.name.clone(),
            crumb.name.chars().count() > 32,
        ));
    }
    container(bar)
        .padding([0, 14])
        .height(32)
        .width(Length::Fill)
        .clip(true)
        .align_y(Alignment::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(t.surface)),
            border: Border {
                color: t.line,
                width: 0.0,
                radius: 0.0.into(),
            },
            text_color: Some(t.ink),
            ..container::Style::default()
        })
        .into()
}

/// Adds a tooltip with `full` when `needed` (text was cut for display, AC-6.4).
fn tip<'a>(
    t: Tokens,
    content: impl Into<Element<'a, Message>>,
    full: String,
    needed: bool,
) -> Element<'a, Message> {
    let content = content.into();
    if !needed {
        return content;
    }
    tooltip(
        content,
        container(text(full).size(12.5).width(Length::Shrink))
            .padding([8, 11])
            .max_width(560)
            .style(move |_| container::Style {
                text_color: Some(t.chrome_ink),
                background: Some(Background::Color(t.chrome)),
                border: Border {
                    color: t.line_strong,
                    width: 1.0,
                    radius: 3.0.into(),
                },
                ..container::Style::default()
            }),
        Position::FollowCursor,
    )
    .into()
}

// ---------------------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------------------

/// Pixel widths of the six columns, from the width of the list (mockup `.res .gr`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cols {
    name: f32,
    size: f32,
    pct: f32,
    items: f32,
    date: f32,
    loc: f32,
}

const GAP: f32 = 14.0;
const PAD_L: f32 = 12.0;
const PAD_R: f32 = 20.0;

fn columns(width: f32) -> Cols {
    let (size, pct, items, date) = (86.0, 138.0, 80.0, 126.0);
    let fixed = size + pct + items + date + GAP * 5.0 + PAD_L + PAD_R;
    let flex = (width - SCROLLBAR_W - fixed).max(0.0);
    Cols {
        name: (flex * 1.5 / 2.5).max(320.0),
        size,
        pct,
        items,
        date,
        loc: (flex / 2.5).max(130.0),
    }
}

fn grid<'a>(t: Tokens, tab: &'a Tab) -> Element<'a, Message> {
    let body = responsive(move |size: Size| grid_body(t, tab, size));
    container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(t.surface)),
            border: Border {
                color: t.line,
                width: 0.0,
                radius: 0.0.into(),
            },
            ..container::Style::default()
        })
        .into()
}

fn grid_body<'a>(t: Tokens, tab: &'a Tab, size: Size) -> Element<'a, Message> {
    let list_h = (size.height - HEADER_H).max(ROW_H);
    let fit = (list_h / ROW_H).floor() as usize;
    tab.viewport_rows.set(fit.max(1));
    let cols = columns(size.width);
    let head = column_header(t, tab, cols);

    let Some(view) = &tab.view else {
        return column![head, empty_note(t, "Reading the results\u{2026}", "", None)].into();
    };
    if view.is_empty() {
        let s = tab.summary();
        // No search or filter and still no rows: the scanned folder itself is empty.
        let nothing_found = !tab.filter.is_active();
        let note = if nothing_found {
            empty_note(
                t,
                "This folder is empty",
                &format!(
                    "The scan finished and found no files or folders in {}.",
                    s.path.display()
                ),
                Some(("New scan", Message::NewScan)),
            )
        } else if tab.pending {
            empty_note(t, "Searching\u{2026}", "", None)
        } else {
            empty_note(
                t,
                "Nothing matches",
                &format!(
                    "No file or folder in {} fits your search and size filter.",
                    s.path.display()
                ),
                Some((
                    "Clear search and filter",
                    Message::Filter(filter_bar::Message::Clear),
                )),
            )
        };
        return column![head, note].into();
    }

    let max_top = view.len().saturating_sub(fit.max(1));
    let top = tab.top.min(max_top);
    let want = (list_h / ROW_H).ceil() as usize;
    let rows = tab.result.source.rows(view, top..top + want);
    let flat = view.flat;
    let needle = tab.filter.search.to_lowercase();
    let mut list = column![].width(Length::Fill);
    for (i, r) in rows.into_iter().enumerate() {
        let index = top + i;
        let selected = tab.selected == Some(r.info.id);
        list = list.push(row_view(t, tab, cols, r, index, selected, flat, &needle));
    }
    let list = mouse_area(
        container(list)
            .width(Length::Fill)
            .height(Length::Fill)
            .clip(true),
    )
    .on_scroll(Message::Scrolled);

    let bar: Element<'a, Message> = if max_top == 0 {
        Space::new().width(SCROLLBAR_W).into()
    } else {
        // The slider counts from the bottom, the list from the top.
        let maxv = max_top as u32;
        vertical_slider(0..=maxv, maxv - top as u32, move |v| {
            Message::Slider((maxv - v) as usize)
        })
        .width(SCROLLBAR_W)
        .height(Length::Fill)
        .style(scrollbar_style(t))
        .into()
    };
    column![
        head,
        row![list, bar].width(Length::Fill).height(Length::Fill)
    ]
    .into()
}

fn scrollbar_style(
    t: Tokens,
) -> impl Fn(&Theme, iced::widget::slider::Status) -> iced::widget::slider::Style {
    use iced::widget::slider::{Handle, HandleShape, Rail, Status, Style};
    move |_, status| {
        let active = matches!(status, Status::Hovered | Status::Dragged);
        Style {
            rail: Rail {
                backgrounds: (Background::Color(t.sunken), Background::Color(t.sunken)),
                width: SCROLLBAR_W,
                border: Border::default(),
            },
            handle: Handle {
                shape: HandleShape::Rectangle {
                    width: 48,
                    border_radius: 4.0.into(),
                },
                background: Background::Color(if active { t.ink_2 } else { t.line_strong }),
                border_width: 2.0,
                border_color: t.sunken,
            },
        }
    }
}

fn empty_note<'a>(
    t: Tokens,
    title: &str,
    detail: &str,
    action: Option<(&str, Message)>,
) -> Element<'a, Message> {
    let mut c = column![text(title.to_string()).font(theme::DISPLAY_BOLD).size(16)]
        .spacing(10)
        .align_x(Alignment::Center);
    if !detail.is_empty() {
        c = c.push(
            container(
                text(detail.to_string())
                    .color(t.ink_2)
                    .align_x(Horizontal::Center),
            )
            .max_width(480),
        );
    }
    if let Some((label, message)) = action {
        c = c.push(small_button(t, label, message));
    }
    container(c)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .padding(40)
        .into()
}

fn column_header<'a>(t: Tokens, tab: &Tab, c: Cols) -> Element<'a, Message> {
    let sortable = |label: &str, key: SortKey, width: f32, right: bool| -> Element<'a, Message> {
        let on = tab.sort == key;
        let arrow = if !on {
            ""
        } else if tab.dir == SortDirection::Ascending {
            " \u{25B2}"
        } else {
            " \u{25BC}"
        };
        let txt = text(format!("{label}{arrow}"))
            .size(13)
            .wrapping(Wrapping::None)
            .width(Length::Fill)
            .align_x(if right {
                Horizontal::Right
            } else {
                Horizontal::Left
            });
        button(txt)
            .padding(0)
            .width(width)
            .height(HEADER_H)
            .style(move |_, status| {
                let hovered = matches!(status, button::Status::Hovered);
                button::Style {
                    background: None,
                    text_color: if on || hovered { t.ink } else { t.ink_2 },
                    ..button::Style::default()
                }
            })
            .on_press(Message::SortBy(key))
            .into()
    };
    let plain = |label: &str, width: f32| -> Element<'a, Message> {
        container(
            text(label.to_string())
                .size(13)
                .color(t.ink_2)
                .wrapping(Wrapping::None),
        )
        .width(width)
        .height(HEADER_H)
        .align_y(Alignment::Center)
        .into()
    };
    container(
        row![
            sortable("Name", SortKey::Name, c.name, false),
            sortable("Size", SortKey::Size, c.size, true),
            plain("Percent of parent", c.pct),
            sortable("Items", SortKey::ItemCount, c.items, true),
            sortable("Modified", SortKey::Modified, c.date, false),
            plain("Location", c.loc),
        ]
        .spacing(GAP)
        .align_y(Alignment::Center),
    )
    .padding(iced::Padding {
        top: 0.0,
        right: PAD_R + SCROLLBAR_W,
        bottom: 0.0,
        left: PAD_L,
    })
    .width(Length::Fill)
    .height(HEADER_H)
    .style(move |_| container::Style {
        background: Some(Background::Color(t.sunken)),
        border: Border {
            color: t.line,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(t.ink),
        ..container::Style::default()
    })
    .into()
}

/// The badge for an entry, if it needs one (AC-2.3, 5.1, 5.2, 5.5, 5.6).
fn badge_of(info: &NodeInfo) -> Option<(&'static str, Tone)> {
    match info.status {
        NodeStatus::SkippedProtected => Some(("Skipped: protected", Tone::Plain)),
        NodeStatus::SkippedCloud => Some(("Skipped: cloud", Tone::Note)),
        NodeStatus::SkippedLoop => Some(("Skipped: loop", Tone::Plain)),
        NodeStatus::NoAccess => Some(("No access", Tone::Bad)),
        NodeStatus::Normal => {
            if info.kind == NodeKind::Link {
                Some(("Link", Tone::Plain))
            } else if info.cloud_placeholder {
                Some(("Online only", Tone::Note))
            } else {
                None
            }
        }
    }
}

/// True when the entry was not read, so it has no size of its own to show.
fn has_no_size(info: &NodeInfo) -> bool {
    info.status != NodeStatus::Normal || info.kind == NodeKind::Link
}

#[allow(clippy::too_many_arguments)]
fn row_view<'a>(
    t: Tokens,
    tab: &Tab,
    c: Cols,
    r: Row,
    index: usize,
    selected: bool,
    flat: bool,
    needle: &str,
) -> Element<'a, Message> {
    let s = tab.summary();
    let info = &r.info;
    let off = has_no_size(info);
    let ink = if off { t.ink_2 } else { t.ink };

    // --- name cell
    let depth = if flat { 0 } else { r.depth };
    let indent = f32::from(depth) * INDENT;
    let badge_tag = badge_of(info);
    let badge_w = badge_tag.map_or(0.0, |(l, _)| l.chars().count() as f32 * 6.2 + 22.0);
    let room = (c.name - indent - 20.0 - 14.0 - 21.0 - badge_w).max(40.0);
    let max_chars = (room / CHAR_W).floor() as usize;
    let cut = info.name.chars().count() > max_chars;
    let shown = shorten_end(&info.name, max_chars);

    let twisty: Element<'a, Message> = if !flat && r.has_children && !off {
        button(
            text(if r.expanded { "\u{25BE}" } else { "\u{25B8}" })
                .size(14)
                .align_x(Horizontal::Center)
                .width(Length::Fill),
        )
        .padding(0)
        .width(20)
        .height(24)
        .style(move |_, status| {
            let hovered = matches!(status, button::Status::Hovered);
            button::Style {
                background: hovered.then_some(Background::Color(t.accent_soft)),
                text_color: t.ink_2,
                border: Border {
                    radius: 3.0.into(),
                    ..Border::default()
                },
                ..button::Style::default()
            }
        })
        .on_press(Message::Toggle(info.id))
        .into()
    } else {
        Space::new().width(20).into()
    };
    let is_folder = info.kind == NodeKind::Folder && !off;
    let icon = container(Space::new())
        .width(14)
        .height(11)
        .style(move |_| container::Style {
            background: is_folder.then_some(Background::Color(t.measure)),
            border: Border {
                color: if is_folder { t.measure } else { t.ink_3 },
                width: 1.5,
                radius: 2.0.into(),
            },
            ..container::Style::default()
        });
    let name: Element<'a, Message> = highlighted(t, &shown, needle, ink);
    let mut name_cell = row![
        Space::new().width(indent),
        twisty,
        icon,
        tip(t, name, info.name.clone(), cut)
    ]
    .spacing(7)
    .align_y(Alignment::Center);
    if let Some((label, tone)) = badge_tag {
        name_cell = name_cell.push(badge(t, label, tone));
    }

    // --- figures
    let size_text = if off {
        "\u{2013}".to_string()
    } else {
        format_size(info.size, s.approximate)
    };
    let figure = |s: String, width: f32| -> Element<'a, Message> {
        text(s)
            .font(theme::DISPLAY)
            .size(13)
            .color(ink)
            .wrapping(Wrapping::None)
            .width(width)
            .align_x(Horizontal::Right)
            .into()
    };
    let pct_cell: Element<'a, Message> = if off || info.parent.is_none() {
        row![
            Space::new().width(Length::Fill),
            figure("\u{2013}".to_string(), 50.0)
        ]
        .spacing(8)
        .width(c.pct)
        .into()
    } else {
        let share = r.percent_of_parent.clamp(0.0, 1.0);
        row![
            progress_bar(0.0..=1.0, share)
                .length(Length::Fill)
                .girth(8)
                .style(ruler_style(t, s.approximate)),
            figure(format!("{:.1}%", share * 100.0), 50.0),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .width(c.pct)
        .into()
    };
    let items = if info.kind == NodeKind::Folder && !off {
        number(info.item_count)
    } else {
        "\u{2013}".to_string()
    };
    let date = info
        .modified
        .map_or_else(|| "\u{2013}".to_string(), format_date);

    // --- location
    let location = info
        .parent
        .and_then(|p| tab.result.source.full_path(p))
        .unwrap_or_else(|| s.path.display().to_string());
    let loc_chars = (c.loc / CHAR_W).floor() as usize;
    let loc_cut = location.chars().count() > loc_chars;
    let loc_shown = shorten_start(&location, loc_chars);
    let loc: Element<'a, Message> = tip(
        t,
        text(loc_shown)
            .size(13)
            .color(t.ink_2)
            .wrapping(Wrapping::None),
        location,
        loc_cut,
    );

    let cells = row![
        container(name_cell).width(c.name).clip(true),
        figure(size_text, c.size),
        pct_cell,
        figure(items, c.items),
        text(date)
            .font(theme::DISPLAY)
            .size(13)
            .color(ink)
            .wrapping(Wrapping::None)
            .width(c.date),
        container(loc).width(c.loc).clip(true),
    ]
    .spacing(GAP)
    .align_y(Alignment::Center);

    button(container(cells).padding(iced::Padding {
        top: 0.0,
        right: PAD_R,
        bottom: 0.0,
        left: PAD_L,
    }))
    .padding(0)
    .width(Length::Fill)
    .height(ROW_H)
    .style(move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: if selected {
                Some(Background::Color(t.accent_soft))
            } else if hovered {
                Some(Background::Color(t.ground))
            } else {
                None
            },
            text_color: ink,
            border: Border::default(),
            ..button::Style::default()
        }
    })
    .on_press(Message::Select { index, id: info.id })
    .into()
}

/// The name, with the part that matches the search marked (AC-7.1). Only plain ASCII text is
/// marked; other names are shown as they are.
fn highlighted<'a>(t: Tokens, shown: &str, needle: &str, ink: Color) -> Element<'a, Message> {
    let plain = || {
        text(shown.to_string())
            .size(13)
            .color(ink)
            .wrapping(Wrapping::None)
            .into()
    };
    if needle.is_empty() || !shown.is_ascii() || !needle.is_ascii() {
        return plain();
    }
    let Some(at) = shown.to_ascii_lowercase().find(needle) else {
        return plain();
    };
    let end = at + needle.len();
    let mark = t.tone(Tone::Note);
    row![
        text(shown[..at].to_string())
            .size(13)
            .color(ink)
            .wrapping(Wrapping::None),
        container(
            text(shown[at..end].to_string())
                .size(13)
                .color(mark.ink)
                .wrapping(Wrapping::None)
        )
        .style(move |_| container::Style {
            background: Some(Background::Color(mark.bg)),
            border: Border {
                color: t.mark,
                width: 0.0,
                radius: 0.0.into(),
            },
            ..container::Style::default()
        }),
        text(shown[end..].to_string())
            .size(13)
            .color(ink)
            .wrapping(Wrapping::None),
    ]
    .into()
}

fn ruler_style(t: Tokens, soft: bool) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(t.sunken),
        bar: Background::Color(if soft {
            Color {
                a: 0.55,
                ..t.measure
            }
        } else {
            t.measure
        }),
        border: Border {
            color: t.line,
            width: 1.0,
            radius: 1.0.into(),
        },
    }
}

// ---------------------------------------------------------------------------------------
// Detail line
// ---------------------------------------------------------------------------------------

fn detail_line<'a>(t: Tokens, tab: &Tab) -> Element<'a, Message> {
    let s = tab.summary();
    let d = &tab.detail;
    let second = match &d.info {
        Some(info) if tab.selected.is_some() => {
            let parent = d.parent.as_deref().map_or_else(
                || "Start of this scan".to_string(),
                |p| format!("Parent folder: {}", shorten_middle(p, 90)),
            );
            format!("{parent}. {}", why_or_size(info, s.approximate))
        }
        Some(info) => format!("Start of this scan. {}", why_or_size(info, s.approximate)),
        None => String::new(),
    };
    let path = container(
        text(d.path.clone())
            .font(theme::BODY_BOLD)
            .size(14)
            .width(Length::Fill),
    )
    .max_height(66)
    .clip(true);
    let b = button(
        text("Show in file manager")
            .size(14)
            .wrapping(Wrapping::None),
    )
    .padding([6, 13])
    .style(theme::button_style(t, Btn::Normal))
    .on_press(Message::ShowInFileManager);
    container(
        row![
            column![path, text(second).size(12.5).color(t.ink_2)]
                .spacing(2)
                .width(Length::Fill),
            b,
        ]
        .spacing(20)
        .align_y(Alignment::Center),
    )
    .padding([11, 20])
    .height(78)
    .width(Length::Fill)
    .style(move |_| container::Style {
        background: Some(Background::Color(t.ground)),
        border: Border {
            color: t.line,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(t.ink),
        ..container::Style::default()
    })
    .into()
}

/// Why an entry has no size, or its size and size on disk (AC-5.5, 5.6, 6.1).
fn why_or_size(info: &NodeInfo, approx: bool) -> String {
    match info.status {
        NodeStatus::SkippedProtected => {
            "Protected system folder. It is never scanned, and its size is not counted.".into()
        }
        NodeStatus::SkippedCloud => "Cloud folder, not scanned. Tick \"Include cloud folders\" \
             on the start screen to scan it."
            .into(),
        NodeStatus::SkippedLoop => {
            "This folder was already reached by another route, so it is not read twice.".into()
        }
        NodeStatus::NoAccess => {
            "You do not have permission to read this folder. Its size is not counted.".into()
        }
        NodeStatus::Normal if info.kind == NodeKind::Link => match &info.link_target {
            Some(target) => format!(
                "Link to {}. Links are listed but not followed.",
                target.display()
            ),
            None => "Link. Links are listed but not followed.".into(),
        },
        NodeStatus::Normal if info.cloud_placeholder => {
            "Stored online. It takes 0 bytes on this disk and was not downloaded.".into()
        }
        NodeStatus::Normal => format!(
            "Size {}, on disk {}",
            format_size(info.size, approx),
            format_size(info.allocated, approx)
        ),
    }
}

// ---------------------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------------------

/// Bytes as the mockup shows them: `1.50 GB`, `312.4 MB`, `820 KB`; with a leading `~` while the
/// result is approximate (AC-2.4): `~1.5 GB`, `~312.4 MB`, `~820 KB`.
pub fn format_size(bytes: u64, approx: bool) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    let (value, unit, exact_decimals) = if b >= KB * KB * KB * KB {
        (b / (KB * KB * KB * KB), "TB", 2)
    } else if b >= KB * KB * KB {
        (b / (KB * KB * KB), "GB", 2)
    } else if b >= KB * KB {
        (b / (KB * KB), "MB", 1)
    } else if b >= KB {
        (b / KB, "KB", 0)
    } else {
        (b, "B", 0)
    };
    if approx {
        let decimals = if unit == "B" || unit == "KB" { 0 } else { 1 };
        format!("~{value:.decimals$} {unit}")
    } else {
        format!("{value:.exact_decimals$} {unit}")
    }
}

pub(super) fn unix_secs(at: std::time::SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Year, month (1 to 12) and day of a count of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// UTC seconds moved to the wall clock of the user's time zone (daylight saving of that date
/// included). The core keeps UTC; every date on screen goes through here (AC-7.5 style: local).
fn local(secs: i64) -> i64 {
    secs.saturating_add(i64::from(
        folder_lookup::platform::localtime::to_local(secs).utc_offset,
    ))
}

/// `19 Dec 2026` from a count of seconds that is already on the wall clock.
fn date_text(wall: i64) -> String {
    let (y, m, d) = civil_from_days(wall.div_euclid(86_400));
    format!("{d} {} {y}", MONTHS[(m - 1) as usize])
}

/// `14:05` from a count of seconds that is already on the wall clock.
fn clock_text(wall: i64) -> String {
    let day = wall.rem_euclid(86_400);
    format!("{:02}:{:02}", day / 3600, day % 3600 / 60)
}

/// `19 Dec 2026 14:05:09` from UTC seconds, in local time: tells two scans of one minute apart.
pub fn format_date_time_seconds(secs: i64) -> String {
    let wall = local(secs);
    format!(
        "{} {}:{:02}",
        date_text(wall),
        clock_text(wall),
        wall.rem_euclid(60)
    )
}

/// `19 Dec 2026` from UTC seconds, in local time.
pub fn format_date(secs: i64) -> String {
    date_text(local(secs))
}

/// `2026-12-19` from UTC seconds, in local time, for file names.
pub fn iso_date(secs: i64) -> String {
    let (y, m, d) = civil_from_days(local(secs).div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// `14:05` from UTC seconds, in local time.
pub fn local_clock(secs: i64) -> String {
    clock_text(local(secs))
}

/// `19 Dec 2026 14:05` from UTC seconds, in local time.
pub fn format_date_time(secs: i64) -> String {
    let wall = local(secs);
    format!("{} {}", date_text(wall), clock_text(wall))
}

/// `47 seconds`, `1 minute 28 seconds`, `less than a second`.
pub fn duration_words(secs: u64) -> String {
    let plural = |n: u64, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match secs {
        0 => "less than a second".to_string(),
        1..=59 => plural(secs, "second"),
        _ if secs < 3600 => {
            let (m, s) = (secs / 60, secs % 60);
            if s == 0 {
                plural(m, "minute")
            } else {
                format!("{} {}", plural(m, "minute"), plural(s, "second"))
            }
        }
        _ => {
            let (h, m) = (secs / 3600, secs % 3600 / 60);
            if m == 0 {
                plural(h, "hour")
            } else {
                format!("{} {}", plural(h, "hour"), plural(m, "minute"))
            }
        }
    }
}

/// Cuts text to `max` characters with an ellipsis at the end. The full text stays in the data;
/// this is only for the cell (AC-6.4).
pub fn shorten_end(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let mut out: String = s.chars().take(keep).collect();
    out.push('\u{2026}');
    out
}

/// Cuts text to `max` characters keeping the end, which is the informative part of a path.
pub fn shorten_start(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let tail: String = s.chars().skip(n - keep).collect();
    format!("\u{2026}{tail}")
}

/// Keeps the start and the end: `C:\Users\Sample\ \u{2026} \Documents\file.txt`.
pub fn shorten_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let head = max * 4 / 9;
    let tail = max - head - 3;
    let a: String = s.chars().take(head).collect();
    let b: String = s.chars().skip(n - tail).collect();
    format!("{a} \u{2026} {b}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use folder_lookup::core::fake::{FakeOptions, FakeTree};
    use std::time::Duration;

    fn tab_with(entries: usize) -> Tab {
        let tree = FakeTree::generate(&FakeOptions {
            entries,
            ..FakeOptions::default()
        });
        let summary = {
            use folder_lookup::core::contract::ResultsSource;
            tree.summary()
        };
        let mut tab = Tab::new(ScanResult {
            summary,
            source: Arc::new(tree),
        });
        wait(&mut tab);
        tab
    }

    fn wait(tab: &mut Tab) {
        let start = Instant::now();
        while tab.pending {
            tab.poll();
            assert!(start.elapsed() < Duration::from_secs(20), "query too slow");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn sizes_follow_the_mockup_and_get_a_tilde_while_approximate() {
        assert_eq!(format_size(0, false), "0 B");
        assert_eq!(format_size(820 * 1024, false), "820 KB");
        assert_eq!(
            format_size(312 * 1024 * 1024 + 400 * 1024, false),
            "312.4 MB"
        );
        assert_eq!(format_size(3 * (1 << 30) / 2, false), "1.50 GB");
        assert_eq!(format_size(1 << 40, false), "1.00 TB");
        assert_eq!(format_size(3 * (1 << 30) / 2, true), "~1.5 GB");
        assert_eq!(format_size(820 * 1024, true), "~820 KB");
        assert_eq!(format_size(12, true), "~12 B");
        assert!(format_size(5, true).starts_with('~'));
    }

    #[test]
    fn dates_read_well_and_follow_the_local_clock() {
        // The pure helpers take seconds already on the wall clock.
        assert_eq!(date_text(0), "1 Jan 1970");
        assert_eq!(date_text(1_797_689_100), "19 Dec 2026");
        assert_eq!(clock_text(1_797_689_100), "14:05");
        assert_eq!(date_text(951_782_400), "29 Feb 2000");
        assert_eq!(date_text(-86_400), "31 Dec 1969");
        // The public ones shift by the platform's offset (AC-11.2: local time).
        let utc = 1_797_689_100;
        let lt = folder_lookup::platform::localtime::to_local(utc);
        assert_eq!(
            format_date_time(utc),
            format!("{} {:02}:{:02}", date_text(local(utc)), lt.hour, lt.minute)
        );
        assert_eq!(
            iso_date(utc),
            format!("{:04}-{:02}-{:02}", lt.year, lt.month, lt.day)
        );
        assert_eq!(local_clock(utc), format!("{:02}:{:02}", lt.hour, lt.minute));
    }

    #[test]
    fn durations_read_as_words() {
        assert_eq!(duration_words(0), "less than a second");
        assert_eq!(duration_words(1), "1 second");
        assert_eq!(duration_words(47), "47 seconds");
        assert_eq!(duration_words(88), "1 minute 28 seconds");
        assert_eq!(duration_words(180), "3 minutes");
        assert_eq!(duration_words(3720), "1 hour 2 minutes");
    }

    #[test]
    fn long_text_is_cut_for_the_cell_and_never_in_the_data() {
        assert_eq!(shorten_end("short", 10), "short");
        assert_eq!(shorten_end("abcdefghij", 6), "abcde\u{2026}");
        assert_eq!(shorten_start("C:\\a\\b\\c\\d", 6), "\u{2026}b\\c\\d");
        let long = "x".repeat(300);
        assert_eq!(shorten_end(&long, 40).chars().count(), 40);
        assert_eq!(shorten_middle(&long, 90).chars().count(), 90);
        // letters with accents count as one character each
        assert_eq!(
            shorten_end("\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}", 3),
            "\u{e9}\u{e9}\u{2026}"
        );
    }

    #[test]
    fn wheel_scrolling_is_a_row_index_and_stays_inside_the_list() {
        assert_eq!(scrolled(10, 0.0, 3.0, 100), (13, 0.0));
        assert_eq!(scrolled(0, 0.0, -3.0, 100), (0, 0.0));
        assert_eq!(scrolled(98, 0.0, 6.0, 100), (100, 0.0));
        // small steps add up to a whole row
        let (top, frac) = scrolled(10, 0.0, 0.6, 100);
        assert_eq!((top, frac > 0.5), (10, true));
        let (top, _) = scrolled(top, frac, 0.6, 100);
        assert_eq!(top, 11);
        // 1,000,000 rows: the last row is reachable and exact
        assert_eq!(scrolled(999_000, 0.0, 5000.0, 999_970), (999_970, 0.0));
        assert_eq!(scrolled(999_969, 0.0, 1.0, 999_970), (999_970, 0.0));
    }

    #[test]
    fn columns_fill_the_width_and_keep_their_minimums() {
        let c = columns(1100.0);
        let sum = c.name + c.size + c.pct + c.items + c.date + c.loc + GAP * 5.0 + PAD_L + PAD_R;
        assert!((sum + SCROLLBAR_W - 1100.0).abs() < 1.0);
        let narrow = columns(800.0);
        assert_eq!((narrow.name, narrow.loc), (320.0, 130.0));
    }

    #[test]
    fn badges_cover_every_kind_of_entry() {
        let mut info = NodeInfo {
            id: 1,
            parent: Some(0),
            name: "x".into(),
            kind: NodeKind::File,
            status: NodeStatus::Normal,
            size: 1,
            allocated: 4096,
            item_count: 0,
            modified: Some(0),
            link_target: None,
            cloud_placeholder: false,
        };
        assert_eq!(badge_of(&info), None);
        info.cloud_placeholder = true;
        assert_eq!(badge_of(&info).unwrap().0, "Online only");
        info.cloud_placeholder = false;
        info.kind = NodeKind::Link;
        assert_eq!(badge_of(&info).unwrap().0, "Link");
        for (status, label) in [
            (NodeStatus::SkippedProtected, "Skipped: protected"),
            (NodeStatus::SkippedCloud, "Skipped: cloud"),
            (NodeStatus::SkippedLoop, "Skipped: loop"),
            (NodeStatus::NoAccess, "No access"),
        ] {
            info.status = status;
            assert_eq!(badge_of(&info).unwrap().0, label);
            assert!(has_no_size(&info));
        }
    }

    #[test]
    fn detail_text_explains_links_and_skipped_entries() {
        let mut info = NodeInfo {
            id: 1,
            parent: Some(0),
            name: "x".into(),
            kind: NodeKind::Link,
            status: NodeStatus::Normal,
            size: 0,
            allocated: 0,
            item_count: 0,
            modified: None,
            link_target: Some(PathBuf::from("D:\\target")),
            cloud_placeholder: false,
        };
        assert!(why_or_size(&info, false).contains("Link to D:\\target"));
        info.kind = NodeKind::Folder;
        info.status = NodeStatus::SkippedProtected;
        assert!(why_or_size(&info, false).contains("never scanned"));
        info.status = NodeStatus::Normal;
        info.size = 2048;
        info.allocated = 4096;
        assert_eq!(why_or_size(&info, false), "Size 2 KB, on disk 4 KB");
        assert_eq!(why_or_size(&info, true), "Size ~2 KB, on disk ~4 KB");
    }

    #[test]
    fn first_query_shows_the_top_level_and_sorts_by_name() {
        let tab = tab_with(5_000);
        let view = tab.view.as_ref().expect("view");
        assert!(!view.flat);
        assert!(!view.is_empty() && view.len() < 5_000);
        let rows = tab.result.source.rows(view, 0..view.len().min(10));
        assert!(rows.iter().all(|r| r.depth == 0));
        let names: Vec<_> = rows.iter().map(|r| r.info.name.to_lowercase()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn opening_a_folder_adds_its_children_and_closing_removes_them() {
        let mut tab = tab_with(5_000);
        let before = tab.len();
        let folder = (0..before)
            .filter_map(|i| tab.row_at(i))
            .find(|r| r.has_children)
            .expect("a folder with children");
        tab.toggle(folder.info.id);
        wait(&mut tab);
        assert!(tab.len() > before);
        tab.toggle(folder.info.id);
        wait(&mut tab);
        assert_eq!(tab.len(), before);
    }

    #[test]
    fn search_and_size_filter_make_a_flat_list_and_clearing_brings_the_tree_back() {
        let mut tab = tab_with(5_000);
        let tree_len = tab.len();
        tab.filter.update(filter_bar::Message::Search("a".into()));
        tab.requery(true);
        wait(&mut tab);
        let view = tab.view.clone().unwrap();
        assert!(view.flat, "AC-7.6: flat while searching");
        assert!(view.len() > tree_len);
        assert!(tab
            .result
            .source
            .rows(&view, 0..20)
            .iter()
            .all(|r| { r.depth == 0 && r.info.name.to_lowercase().contains('a') }));
        tab.filter.update(filter_bar::Message::Clear);
        tab.requery(true);
        wait(&mut tab);
        assert!(!tab.view.as_ref().unwrap().flat);
        assert_eq!(tab.len(), tree_len);
        // a size filter alone is flat too
        tab.filter.update(filter_bar::Message::Min("1".into()));
        tab.requery(true);
        wait(&mut tab);
        assert!(tab.view.as_ref().unwrap().flat);
    }

    #[test]
    fn a_stale_reply_is_dropped() {
        let mut tab = tab_with(20_000);
        // Two requests in a row: only the second may be installed.
        tab.filter
            .update(filter_bar::Message::Search("zzzz".into()));
        tab.submit();
        let first = tab.latest;
        tab.filter.update(filter_bar::Message::Search("a".into()));
        tab.submit();
        let second = tab.latest;
        assert_ne!(first, second);
        wait(&mut tab);
        let view = tab.view.as_ref().unwrap();
        assert_eq!(view.request_id, second);
        assert!(!view.is_empty(), "the newer search for 'a' won");
    }

    #[test]
    fn sorting_toggles_direction_and_picks_a_sensible_first_direction() {
        let mut tab = tab_with(5_000);
        tab.set_sort(SortKey::Size);
        assert_eq!(tab.dir, SortDirection::Descending);
        wait(&mut tab);
        let view = tab.view.clone().unwrap();
        let rows = tab.result.source.rows(&view, 0..view.len().min(50));
        assert!(rows.windows(2).all(|w| w[0].info.size >= w[1].info.size));
        tab.set_sort(SortKey::Size);
        assert_eq!(tab.dir, SortDirection::Ascending);
        tab.set_sort(SortKey::Name);
        assert_eq!(tab.dir, SortDirection::Ascending);
    }

    #[test]
    fn selection_gives_breadcrumb_detail_and_keys_move_it() {
        let mut tab = tab_with(5_000);
        tab.viewport_rows.set(10);
        tab.key(Key::Down);
        let first = tab.selected.expect("selected");
        assert_eq!(tab.selected_index, Some(0));
        assert_eq!(tab.crumbs.last().map(|c| c.id), Some(first));
        assert_eq!(tab.crumbs.first().map(|c| c.id), Some(0));
        assert!(tab.detail.path.len() > tab.summary().path.display().to_string().len());
        tab.key(Key::Down);
        assert_eq!(tab.selected_index, Some(1));
        tab.key(Key::PageDown);
        assert_eq!(tab.selected_index, Some(11));
        assert!(tab.top > 0, "the list followed the selection");
        tab.key(Key::End);
        assert_eq!(tab.selected_index, Some(tab.len() - 1));
        assert_eq!(tab.top, tab.max_top());
        tab.key(Key::Home);
        assert_eq!((tab.selected_index, tab.top), (Some(0), 0));
    }

    #[test]
    fn breadcrumb_click_opens_the_parents_and_reveals_the_item() {
        let mut tab = tab_with(5_000);
        tab.viewport_rows.set(10);
        let folder = (0..tab.len())
            .filter_map(|i| tab.row_at(i))
            .find(|r| r.has_children)
            .unwrap();
        tab.toggle(folder.info.id);
        wait(&mut tab);
        let child = tab
            .row_at(
                tab.view
                    .as_ref()
                    .unwrap()
                    .ids
                    .iter()
                    .position(|&i| i == folder.info.id)
                    .unwrap()
                    + 1,
            )
            .unwrap();
        // Collapse the parent, then jump to the child through its breadcrumb.
        tab.toggle(folder.info.id);
        wait(&mut tab);
        tab.goto(child.info.id);
        wait(&mut tab);
        assert!(tab.expanded.contains(&folder.info.id));
        assert!(tab.selected_index.is_some(), "the child is in the list");
    }

    #[test]
    fn empty_scan_and_no_match_are_different_states() {
        let tree = FakeTree::generate(&FakeOptions {
            entries: 1,
            ..FakeOptions::default()
        });
        let summary = {
            use folder_lookup::core::contract::ResultsSource;
            tree.summary()
        };
        let mut tab = Tab::new(ScanResult {
            summary,
            source: Arc::new(tree),
        });
        wait(&mut tab);
        assert_eq!(tab.len(), 0);
        assert!(!tab.filter.is_active(), "empty folder state");

        let mut tab = tab_with(2_000);
        tab.filter
            .update(filter_bar::Message::Search("qqqqqqqq".into()));
        tab.requery(true);
        wait(&mut tab);
        assert_eq!(tab.len(), 0);
        assert!(tab.filter.is_active(), "no-match state");
    }

    #[test]
    fn a_million_rows_scroll_to_the_very_end() {
        let mut tab = tab_with(1_000_000);
        tab.viewport_rows.set(25);
        let len = tab.len();
        assert!(len > 0);
        tab.scroll(ScrollDelta::Lines { x: 0.0, y: -1e9 });
        assert_eq!(tab.top, tab.max_top());
        let view = tab.view.clone().unwrap();
        let rows = tab.result.source.rows(&view, tab.top..tab.top + 25);
        assert_eq!(rows.len(), 25.min(len));
        tab.scroll(ScrollDelta::Lines { x: 0.0, y: 1e9 });
        assert_eq!(tab.top, 0);
    }

    #[test]
    fn partial_and_approximate_banners_are_listed() {
        use folder_lookup::core::fake::FakeOptions;
        let make = |kind, state| {
            let tree = FakeTree::generate(&FakeOptions {
                entries: 100,
                scan_kind: kind,
                state,
                ..FakeOptions::default()
            });
            let summary = {
                use folder_lookup::core::contract::ResultsSource;
                tree.summary()
            };
            Tab::new(ScanResult {
                summary,
                source: Arc::new(tree),
            })
        };
        let t = theme::LIGHT;
        // The coverage banner (folders left out) comes on top of the kind and state banners.
        let extra = |tab: &Tab| usize::from(coverage_text(tab.summary()).is_some());
        let full = make(ScanKind::Full, ResultState::Complete);
        assert_eq!(banners(t, &full).len(), extra(&full));
        let quick = make(ScanKind::Quick, ResultState::Complete);
        assert_eq!(banners(t, &quick).len(), 1 + extra(&quick));
        for reason in [
            PartialReason::Cancelled,
            PartialReason::NormalModeLimit,
            PartialReason::MemoryLimit,
            PartialReason::Disconnected,
        ] {
            let tab = make(ScanKind::Full, ResultState::Partial(reason));
            assert_eq!(banners(t, &tab).len(), 1 + extra(&tab), "{reason:?}");
        }
        let both = make(
            ScanKind::Quick,
            ResultState::Partial(PartialReason::Cancelled),
        );
        assert_eq!(banners(t, &both).len(), 2 + extra(&both));
    }

    #[test]
    fn coverage_text_uses_the_counts_of_the_summary() {
        let tree = FakeTree::generate(&FakeOptions {
            entries: 100,
            ..FakeOptions::default()
        });
        let mut s = {
            use folder_lookup::core::contract::ResultsSource;
            tree.summary()
        };
        s.no_access_count = 0;
        s.skipped_count = 0;
        assert_eq!(coverage_text(&s), None);
        s.no_access_count = 1;
        let one = coverage_text(&s).unwrap();
        assert!(one.contains("1 folder could not be read") && one.contains("is not counted"));
        s.no_access_count = 1234;
        s.skipped_count = 2;
        let both = coverage_text(&s).unwrap();
        assert!(both.contains("1,234 folders could not be read"), "{both}");
        assert!(both.contains("2 folders were skipped on purpose"), "{both}");
        assert!(!both.to_lowercase().contains("faster"));
    }

    #[test]
    fn banner_buttons_ask_for_the_right_scan() {
        let mut state = State::new(vec![{
            let tree = FakeTree::generate(&FakeOptions {
                entries: 100,
                ..FakeOptions::default()
            });
            let summary = {
                use folder_lookup::core::contract::ResultsSource;
                tree.summary()
            };
            ScanResult {
                summary,
                source: Arc::new(tree),
            }
        }]);
        match state.update(Message::Scan {
            kind: ScanKind::Full,
            mode: ScanMode::Performance,
        }) {
            Action::Scan { kind, mode, path } => {
                assert_eq!((kind, mode), (ScanKind::Full, ScanMode::Performance));
                assert_eq!(path, PathBuf::from("Fake Drive"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(state.update(Message::NewScan), Action::NewScan);
        assert!(matches!(
            state.update(Message::ShowInFileManager),
            Action::ShowInFileManager(_)
        ));
    }
}
