//! The contract between the core and the UI (task B1).
//!
//! The UI talks to the core only through the types and traits in this file:
//!
//! * [`ScanService`] starts scans and returns a [`ScanHandle`] (events plus cancel).
//! * [`ResultsSource`] answers questions about one finished (or partial) result:
//!   nodes, breadcrumbs, and combined search, sort and size-filter queries.
//! * [`HistoryService`] lists saved versions and compares two of them.
//! * [`ExportService`] checks a CSV destination and writes the export.
//!
//! `core::fake` implements all of these on generated data (up to 1,000,000 entries),
//! so the UI can be built before the real scanner exists. The real core implements
//! the same traits later, so the UI does not change.
//!
//! Rules that hold for every implementation:
//! * Read-only: nothing here modifies a scanned file or folder.
//! * Nothing blocks the UI thread: scans run on their own thread and report through a
//!   channel; queries run through [`QueryRunner`].
//! * Sizes are bytes. Dates are UTC seconds since 1970-01-01.

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::settings::ThemeChoice;

// ---------------------------------------------------------------------------
// Limits from `plan\specs.md`
// ---------------------------------------------------------------------------

/// Normal mode stops a full scan after this many items (files and folders together).
pub const NORMAL_MODE_ITEM_LIMIT: u64 = 500_000;
/// Normal mode shows a "limit is near" notice at this many items.
pub const NORMAL_MODE_NOTICE_ITEMS: u64 = 200_000;
/// A memory warning is raised at 2 GB.
pub const MEMORY_WARNING_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The scan stops cleanly, marked partial, at 4 GB.
pub const MEMORY_HARD_CAP_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// At most one [`ScanEvent::Progress`] per this interval.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// Scan versions kept per path (AC-10.1).
pub const KEPT_VERSIONS: usize = 3;
/// Deepest directory level the scanner enters.
pub const MAX_DEPTH: u32 = 1024;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every failure the core reports. `Display` gives the text the UI can show as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// The path does not exist (AC-1.3).
    PathNotFound(PathBuf),
    /// The path exists but cannot be read (AC-1.3).
    NotReadable(PathBuf),
    /// The user picked the system root; it is never scanned (AC-5.4).
    SystemFolderRefused(PathBuf),
    /// Export destination lies inside a scanned folder (AC-9.5).
    InsideScannedFolder(PathBuf),
    /// A drive disappeared during a scan (AC-11.1).
    DriveDisconnected(PathBuf),
    /// The work was cancelled.
    Cancelled,
    /// Memory use reached the hard cap.
    MemoryLimit,
    /// The user declined the administrator prompt.
    ElevationDeclined,
    /// A size filter is invalid (AC-7.3).
    InvalidFilter(FilterError),
    /// A node id is unknown to the result.
    UnknownNode(NodeId),
    /// A comparison needs two saved versions (AC-10.2).
    NeedTwoVersions,
    /// A version id is unknown.
    UnknownVersion(u64),
    /// Another input problem, with text for the user.
    InvalidInput(String),
    /// Another read or write failure, with text for the user.
    Io(String),
    /// The operation is not available on this platform or not built yet.
    NotImplemented(&'static str),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathNotFound(p) => write!(f, "The path does not exist: {}", p.display()),
            Self::NotReadable(p) => write!(f, "The path cannot be read: {}", p.display()),
            Self::SystemFolderRefused(p) => write!(
                f,
                "{} is a protected system folder. It is never scanned.",
                p.display()
            ),
            Self::InsideScannedFolder(p) => write!(
                f,
                "{} is inside a scanned folder. Choose another location.",
                p.display()
            ),
            Self::DriveDisconnected(p) => write!(f, "The drive {} was disconnected.", p.display()),
            Self::Cancelled => write!(f, "Cancelled."),
            Self::MemoryLimit => write!(f, "The memory limit was reached."),
            Self::ElevationDeclined => write!(f, "Administrator rights were declined."),
            Self::InvalidFilter(e) => write!(f, "{e}"),
            Self::UnknownNode(id) => write!(f, "Unknown item {id}."),
            Self::NeedTwoVersions => write!(f, "Two saved scans are needed to compare."),
            Self::UnknownVersion(id) => write!(f, "Unknown saved scan {id}."),
            Self::InvalidInput(m) | Self::Io(m) => write!(f, "{m}"),
            Self::NotImplemented(what) => write!(f, "Not available yet: {what}."),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<FilterError> for CoreError {
    fn from(e: FilterError) -> Self {
        Self::InvalidFilter(e)
    }
}

// ---------------------------------------------------------------------------
// Drives
// ---------------------------------------------------------------------------

/// Kind of drive shown in the picker (AC-1.1, AC-4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriveKind {
    Ssd,
    Hdd,
    Removable,
    Network,
    /// Detection failed. Treated as HDD for thread counts; shown as "unknown".
    Unknown,
}

impl DriveKind {
    /// Label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssd => "SSD",
            Self::Hdd => "HDD",
            Self::Removable => "Removable",
            Self::Network => "Network",
            Self::Unknown => "Unknown",
        }
    }

    /// True when thread counts should follow the HDD rule (few threads, sequential).
    pub fn behaves_like_hdd(self) -> bool {
        !matches!(self, Self::Ssd)
    }
}

/// One mounted drive or volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveInfo {
    /// Mount point, for example `C:\` on Windows or `/` on Linux.
    pub root: PathBuf,
    /// Volume label, if any.
    pub label: Option<String>,
    pub kind: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

// ---------------------------------------------------------------------------
// Nodes and results
// ---------------------------------------------------------------------------

/// Index of an entry inside one result. Stable for the life of that result.
pub type NodeId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Folder,
    File,
    /// Symlink, junction or other reparse point. Never followed; size 0 (AC-5.6).
    Link,
}

/// Why an entry was or was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeStatus {
    /// Read normally.
    Normal,
    /// "skipped: protected": system root, recycle bin, pseudo file systems (AC-5.1, 5.2).
    SkippedProtected,
    /// "skipped: cloud": OneDrive, Google Drive and similar (AC-5.5).
    SkippedCloud,
    /// "skipped: loop": a directory reached twice (specs, loops).
    SkippedLoop,
    /// "no access": a folder that could not be opened (AC-2.3).
    NoAccess,
}

impl NodeStatus {
    /// Badge text, or `None` for a normal entry.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Normal => None,
            Self::SkippedProtected => Some("skipped: protected"),
            Self::SkippedCloud => Some("skipped: cloud"),
            Self::SkippedLoop => Some("skipped: loop"),
            Self::NoAccess => Some("no access"),
        }
    }
}

/// Everything the UI needs to draw one entry (AC-6.1, AC-6.4).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeInfo {
    pub id: NodeId,
    /// `None` only for the root of the result.
    pub parent: Option<NodeId>,
    /// Full name, never truncated (AC-6.4). The UI truncates for display.
    pub name: String,
    pub kind: NodeKind,
    pub status: NodeStatus,
    /// Logical size in bytes (folders: total of everything below).
    pub size: u64,
    /// Allocated size on disk in bytes.
    pub allocated: u64,
    /// Number of items below a folder (files and folders). 0 for files and links.
    pub item_count: u64,
    /// UTC seconds since 1970; `None` if unknown.
    pub modified: Option<i64>,
    /// Target of a link, shown in the detail line (AC-5.6).
    pub link_target: Option<PathBuf>,
    /// A cloud placeholder file: counts as 0 bytes on disk and is flagged (AC-5.5).
    pub cloud_placeholder: bool,
}

/// One row of the list: a node plus how to draw it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub info: NodeInfo,
    /// Indent level in tree mode; always 0 in flat mode.
    pub depth: u16,
    /// Folder is open (tree mode only).
    pub expanded: bool,
    /// Folder has children that can be opened.
    pub has_children: bool,
    /// Size as a fraction of the parent's size, 0.0 to 1.0. 0.0 for the root.
    pub percent_of_parent: f32,
}

/// One step of the breadcrumb (AC-6.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub id: NodeId,
    pub name: String,
}

/// Why a result is incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartialReason {
    /// The user cancelled (AC-3.5).
    Cancelled,
    /// Normal mode hit its item limit (AC-4.3a).
    NormalModeLimit,
    /// Memory reached the hard cap.
    MemoryLimit,
    /// The drive disconnected (AC-11.1).
    Disconnected,
}

impl PartialReason {
    /// Badge text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Cancelled => "partial: cancelled",
            Self::NormalModeLimit => "partial: normal mode limit",
            Self::MemoryLimit => "partial: memory limit",
            Self::Disconnected => "partial: disconnected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultState {
    Complete,
    Partial(PartialReason),
}

/// Summary of one result, for the header, badges and banners.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultSummary {
    /// Root node of the result (always `0` in the fake source).
    pub root: NodeId,
    /// The path that was scanned.
    pub path: PathBuf,
    pub scan_kind: ScanKind,
    pub mode: ScanMode,
    pub state: ResultState,
    /// True for a quick scan: show the badge, tildes and banner (AC-2.4). A full scan of the
    /// same path clears it (AC-2.5).
    pub approximate: bool,
    pub total_size: u64,
    pub total_allocated: u64,
    pub file_count: u64,
    pub folder_count: u64,
    pub taken_at: SystemTime,
    pub elapsed: Duration,
    /// True when the scanned path is a whole drive (affects where CSV may be saved, AC-9.5).
    pub whole_drive: bool,
    /// Folders that could not be opened ("no access"). Added in B9 for the banner text.
    pub no_access_count: u64,
    /// Folders skipped on purpose: protected, cloud or loop. Added in B9.
    pub skipped_count: u64,
}

/// Read access to one result. Implementations are cheap to share between threads.
pub trait ResultsSource: Send + Sync {
    fn summary(&self) -> ResultSummary;
    fn node(&self, id: NodeId) -> Option<NodeInfo>;
    /// Full location as text (lossy for names that are not valid UTF-8). Never shortened.
    fn full_path(&self, id: NodeId) -> Option<String>;
    /// Root first, the node itself last (AC-6.2).
    fn breadcrumb(&self, id: NodeId) -> Vec<Crumb>;
    /// Runs a combined search, sort and filter. Checks `cancel` often and returns
    /// `Err(CoreError::Cancelled)` when it is set. Call it through [`QueryRunner`], not on
    /// the UI thread.
    fn query(&self, request: &QueryRequest, cancel: &CancelFlag) -> Result<QueryView, CoreError>;
    /// The rows of `view` in `range` (clamped to the view). Cheap: call it for the visible
    /// window only.
    fn rows(&self, view: &QueryView, range: Range<usize>) -> Vec<Row>;
    /// Approximate memory held by this result, for the 2 GB and 4 GB rules.
    fn memory_bytes(&self) -> u64;
}

// ---------------------------------------------------------------------------
// Scan options and requests
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScanKind {
    /// Fast, approximate (NTFS metadata, or a metadata-only walk off Windows) (F2).
    Quick,
    /// Exact sizes, allocated size, hard links once (F3).
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScanMode {
    /// Threads up to the core count, normal priority (F4).
    Performance,
    /// Background priority, at most a quarter of the CPU, 500,000-item limit for full scans.
    #[default]
    Normal,
}

/// Options for one scan request. Applies to every start point in the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    pub kind: ScanKind,
    pub mode: ScanMode,
    /// "Include cloud folders" (AC-5.5). A start point inside a cloud root is always scanned.
    pub include_cloud: bool,
    /// The system root, never scanned (AC-5.1). The app fills it from the platform; tests
    /// point it at a fake folder. `None` means nothing is protected as system root.
    pub system_root: Option<PathBuf>,
    /// Cloud sync roots (OneDrive, Google Drive, iCloud). Filled from the platform; tests
    /// point them at fake folders.
    pub cloud_roots: Vec<PathBuf>,
    /// Test override for the CPU core count (AC-4.3 needs a supplied count). `None` = real.
    pub cpu_cores: Option<usize>,
    /// Memory in bytes of results the caller keeps alive while this scan runs (for example the
    /// result on screen). The 4 GB cap counts it, so the cap covers the whole app (I4). Finished
    /// items of the same queue are added by the core itself. 0 when nothing is held.
    pub held_bytes: u64,
}

impl ScanOptions {
    pub fn new(kind: ScanKind, mode: ScanMode) -> Self {
        Self {
            kind,
            mode,
            include_cloud: false,
            system_root: None,
            cloud_roots: Vec::new(),
            cpu_cores: None,
            held_bytes: 0,
        }
    }
}

/// A scan request: one or more start points scanned one after another (AC-1.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanRequest {
    pub starts: Vec<PathBuf>,
    pub options: ScanOptions,
}

// ---------------------------------------------------------------------------
// Progress events and cancel
// ---------------------------------------------------------------------------

/// Counters shown on the progress screen (AC-3.4). The core sends at most one per
/// [`PROGRESS_INTERVAL`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScanProgress {
    /// Zero-based position in the queue.
    pub item_index: usize,
    pub item_total: usize,
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    pub current_folder: PathBuf,
    pub elapsed: Duration,
}

/// A notice the progress screen shows without stopping the scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanNotice {
    /// 200,000 items reached in normal mode (AC-4.3a).
    NearNormalLimit { items: u64, limit: u64 },
    /// Memory reached 2 GB.
    MemoryWarning { bytes: u64 },
}

/// A finished (complete or partial) result.
#[derive(Clone)]
pub struct ScanResult {
    pub summary: ResultSummary,
    pub source: Arc<dyn ResultsSource>,
}

impl fmt::Debug for ScanResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScanResult")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

/// Everything a running scan tells the UI, in order.
#[derive(Debug, Clone)]
pub enum ScanEvent {
    /// Queue item `index` begins.
    ItemStarted {
        index: usize,
        total: usize,
        path: PathBuf,
        drive_kind: DriveKind,
    },
    Progress(ScanProgress),
    Notice {
        index: usize,
        notice: ScanNotice,
    },
    /// The drive of queue item `index` vanished (AC-11.1, AC-11.2). The item then ends with
    /// `ItemFinished` marked `Partial(Disconnected)` and the queue moves on.
    DriveDisconnected {
        index: usize,
        drive: PathBuf,
        at: SystemTime,
    },
    /// Item `index` ended with a result (complete or partial).
    ItemFinished {
        index: usize,
        result: ScanResult,
    },
    /// Item `index` could not run at all; the queue moves on.
    ItemFailed {
        index: usize,
        error: CoreError,
    },
    /// Always the last event. `cancelled_all` is true after "Cancel all".
    Finished {
        cancelled_all: bool,
    },
}

/// Shared stop flag for queries and scans.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The two cancel buttons (AC-1.5). Shared between the UI and the scan thread.
#[derive(Debug, Default)]
pub struct ScanControl {
    all: AtomicBool,
    /// Bumped by every "Cancel this scan". The scanner remembers the value when an item
    /// starts and stops that item when it changes.
    skip_generation: AtomicU64,
}

impl ScanControl {
    pub fn new() -> Self {
        Self::default()
    }
    /// "Cancel this scan": stops the current item, keeps its partial tree, moves on.
    pub fn cancel_this(&self) {
        self.skip_generation.fetch_add(1, Ordering::SeqCst);
    }
    /// "Cancel all": stops the current item (partial tree kept) and drops the rest of the queue.
    pub fn cancel_all(&self) {
        self.all.store(true, Ordering::SeqCst);
    }
    pub fn all_cancelled(&self) -> bool {
        self.all.load(Ordering::SeqCst)
    }
    /// For the scanner: call when an item starts.
    pub fn item_token(&self) -> ItemToken {
        ItemToken {
            generation: self.skip_generation.load(Ordering::SeqCst),
        }
    }
    /// For the scanner: should the item that started with `token` stop now?
    pub fn should_stop(&self, token: ItemToken) -> bool {
        self.all_cancelled() || self.skip_generation.load(Ordering::SeqCst) != token.generation
    }
}

/// Remembered by the scanner at the start of a queue item. See [`ScanControl::item_token`].
#[derive(Debug, Clone, Copy)]
pub struct ItemToken {
    generation: u64,
}

/// What `ScanService::start` returns: the event stream and the cancel control.
pub struct ScanHandle {
    pub events: Receiver<ScanEvent>,
    pub control: Arc<ScanControl>,
}

impl ScanHandle {
    pub fn cancel_this(&self) {
        self.control.cancel_this();
    }
    pub fn cancel_all(&self) {
        self.control.cancel_all();
    }
}

/// Starts scans. The fake and the real core both implement it.
pub trait ScanService: Send + Sync {
    /// Starts the queue on a background thread. Returns at once. Bad start points are
    /// reported as `ScanEvent::ItemFailed`, except an empty queue, which is an error here.
    fn start(&self, request: ScanRequest) -> Result<ScanHandle, CoreError>;
}

// ---------------------------------------------------------------------------
// Queries: search, sort and size filter together (F7)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    ItemCount,
    Modified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortDirection {
    #[default]
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SizeUnit {
    B,
    KB,
    MB,
    GB,
}

impl SizeUnit {
    /// Bytes per unit. Units are binary (1 KB = 1024 B), like Windows Explorer.
    pub fn bytes(self) -> u64 {
        match self {
            Self::B => 1,
            Self::KB => 1024,
            Self::MB => 1024 * 1024,
            Self::GB => 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterField {
    Min,
    Max,
}

/// Why a size filter was rejected (AC-7.3). `Display` is the inline error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterError {
    NotANumber(FilterField),
    MinAboveMax,
}

impl fmt::Display for FilterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotANumber(FilterField::Min) => write!(f, "Minimum size must be a number."),
            Self::NotANumber(FilterField::Max) => write!(f, "Maximum size must be a number."),
            Self::MinAboveMax => write!(f, "Minimum size is larger than maximum size."),
        }
    }
}

impl std::error::Error for FilterError {}

/// Size filter in bytes. Both ends are inclusive; `None` means no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SizeFilter {
    pub min: Option<u64>,
    pub max: Option<u64>,
}

impl SizeFilter {
    /// Turns what the user typed into a filter. Empty text means "no limit".
    /// Accepts digits with an optional decimal point (`1`, `2.5`); anything else is an error.
    pub fn parse(
        min_text: &str,
        min_unit: SizeUnit,
        max_text: &str,
        max_unit: SizeUnit,
    ) -> Result<Self, FilterError> {
        let min = parse_amount(min_text, min_unit, FilterField::Min)?;
        let max = parse_amount(max_text, max_unit, FilterField::Max)?;
        if let (Some(a), Some(b)) = (min, max) {
            if a > b {
                return Err(FilterError::MinAboveMax);
            }
        }
        Ok(Self { min, max })
    }

    pub fn is_active(&self) -> bool {
        self.min.is_some() || self.max.is_some()
    }

    pub fn matches(&self, size: u64) -> bool {
        self.min.is_none_or(|m| size >= m) && self.max.is_none_or(|m| size <= m)
    }
}

fn parse_amount(
    text: &str,
    unit: SizeUnit,
    field: FilterField,
) -> Result<Option<u64>, FilterError> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let bad = || FilterError::NotANumber(field);
    if !t.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(bad());
    }
    let value: f64 = t.parse().map_err(|_| bad())?;
    if !value.is_finite() {
        return Err(bad());
    }
    // Precision loss above 2^53 bytes is irrelevant for a filter box.
    Ok(Some((value * unit.bytes() as f64).round() as u64))
}

/// One search, sort and filter request. A newer request replaces an older one (AC-7.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRequest {
    /// Chosen by [`QueryRunner::submit`]; the reply carries it back.
    pub id: u64,
    /// Show the descendants of this node (normally the result root).
    pub root: NodeId,
    /// Case-insensitive substring of the name. Plain string matching only (AC-7.1).
    pub search: String,
    pub sort: SortKey,
    pub direction: SortDirection,
    pub size: SizeFilter,
    /// Folders that are open in tree mode.
    pub expanded: HashSet<NodeId>,
}

impl QueryRequest {
    pub fn new(root: NodeId) -> Self {
        Self {
            id: 0,
            root,
            search: String::new(),
            sort: SortKey::Name,
            direction: SortDirection::Ascending,
            size: SizeFilter::default(),
            expanded: HashSet::new(),
        }
    }

    /// With a search or size filter on, matches show as one flat list; otherwise the tree
    /// returns (AC-7.6).
    pub fn is_flat(&self) -> bool {
        !self.search.is_empty() || self.size.is_active()
    }
}

/// The ordered rows a request produced. Holds ids only (4 bytes per row), so 1,000,000 rows
/// cost about 4 MB (plus 2 MB of depths in tree mode). Fetch row data with
/// [`ResultsSource::rows`] for the visible window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryView {
    pub request_id: u64,
    /// True when the list is flat (search or filter active).
    pub flat: bool,
    pub ids: Vec<NodeId>,
    /// Indent per row in tree mode; empty in flat mode.
    pub depths: Vec<u16>,
    /// Folders open in this view (copied from the request).
    pub expanded: HashSet<NodeId>,
}

impl QueryView {
    pub fn len(&self) -> usize {
        self.ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// The answer to one [`QueryRequest`].
#[derive(Debug)]
pub struct QueryReply {
    pub request_id: u64,
    pub result: Result<QueryView, CoreError>,
}

/// Runs queries off the UI thread and makes the newest request win (AC-7.4).
///
/// Call `submit` on every change of search, sort, filter or open folders. It cancels the
/// previous request, starts the new one and returns the new request id. The UI keeps that id
/// and ignores any [`QueryReply`] with another id.
#[derive(Debug, Default)]
pub struct QueryRunner {
    latest: Option<CancelFlag>,
    next_id: u64,
}

impl QueryRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn submit(
        &mut self,
        source: Arc<dyn ResultsSource>,
        mut request: QueryRequest,
        reply: Sender<QueryReply>,
    ) -> u64 {
        if let Some(previous) = self.latest.take() {
            previous.cancel();
        }
        self.next_id += 1;
        let id = self.next_id;
        request.id = id;
        let cancel = CancelFlag::new();
        self.latest = Some(cancel.clone());
        std::thread::spawn(move || {
            let result = source.query(&request, &cancel);
            // The receiver may be gone when the window closed; nothing to do then.
            let _ = reply.send(QueryReply {
                request_id: id,
                result,
            });
        });
        id
    }
}

// ---------------------------------------------------------------------------
// History and comparison (F10)
// ---------------------------------------------------------------------------

/// One saved complete full scan of a path.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionInfo {
    pub id: u64,
    pub path: PathBuf,
    pub taken_at: SystemTime,
    pub total_size: u64,
    pub item_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareRequest {
    pub path: PathBuf,
    /// Version id of the older scan.
    pub older: u64,
    /// Version id of the newer scan.
    pub newer: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Changed,
    New,
    Removed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompareRow {
    /// Full location, never shortened.
    pub path: String,
    pub kind: NodeKind,
    pub change: ChangeKind,
    /// `None` for a new item.
    pub old_size: Option<u64>,
    /// `None` for a removed item.
    pub new_size: Option<u64>,
    /// `new - old`, with a missing side counted as 0.
    pub delta: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompareResult {
    pub older: VersionInfo,
    pub newer: VersionInfo,
    pub rows: Vec<CompareRow>,
    pub total_delta: i64,
}

/// Saved versions and comparison. The older version is read from disk (AC-10.3).
pub trait HistoryService: Send + Sync {
    /// Saved versions of `path`, newest first, at most [`KEPT_VERSIONS`].
    fn versions(&self, path: &std::path::Path) -> Result<Vec<VersionInfo>, CoreError>;
    fn compare(&self, request: &CompareRequest) -> Result<CompareResult, CoreError>;
}

// ---------------------------------------------------------------------------
// Export (F9)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportScope {
    /// The rows currently visible: current search, sort and filter; with nothing filtered,
    /// only the rows shown (a closed folder is one row) (AC-9.1a).
    WhatISee,
    /// Every entry of the scan.
    WholeScan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRequest {
    pub scope: ExportScope,
    pub destination: PathBuf,
    /// The query behind "what I see".
    pub query: QueryRequest,
}

/// Result of checking a destination before the save dialog closes (AC-9.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationCheck {
    Allowed,
    /// Allowed after the user has read this notice (whole-drive scan, location on that drive).
    AllowedAfterNotice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub rows: u64,
}

pub trait ExportService: Send + Sync {
    /// `Err(CoreError::InsideScannedFolder)` for a refused location (AC-9.5).
    fn check_destination(
        &self,
        destination: &std::path::Path,
    ) -> Result<DestinationCheck, CoreError>;
    /// Writes the CSV. This and the app's own settings/history are the only writes the app makes.
    fn export(&self, request: &ExportRequest) -> Result<ExportReport, CoreError>;
}

// ---------------------------------------------------------------------------
// Disk health (F14, task H3). Readings live in memory only (AC-14.11): nothing here is saved
// or exported, and no type has a place for a drive serial number.
// ---------------------------------------------------------------------------

/// The longest the app waits for a drive (AC-14.7).
pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a value or a whole health report is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unavailable {
    /// The drive may report more to an administrator (AC-14.8).
    NeedsAdministrator,
    /// The drive or its USB adapter does not support the query.
    NotSupported,
    /// Windows refused the query.
    AccessRefused,
    /// No answer within [`HEALTH_TIMEOUT`].
    NoAnswer,
    VirtualDisk,
    /// Network and cloud drives are never queried.
    NetworkOrCloud,
    /// macOS and Linux for now (AC-14.13).
    NotSupportedOnSystem,
    /// The drive answered but did not give this value, or gave an implausible one.
    NotReported,
    /// The drive was removed during the reading.
    Removed,
    /// A sleeping disk that was left asleep. Not produced until task H1 proves the detection.
    Asleep,
    /// SATA attribute 5, 197 or 198 is above the sector count limit (AC-14.22).
    UnclearSectorCount,
}

impl Unavailable {
    /// The short reason shown after "Not available:".
    pub fn label(self) -> &'static str {
        match self {
            Self::NeedsAdministrator => "needs administrator",
            Self::NotSupported => "not supported by this drive or its USB adapter",
            Self::AccessRefused => "access refused",
            Self::NoAnswer => "the drive did not answer",
            Self::VirtualDisk => "virtual disk",
            Self::NetworkOrCloud => "network or cloud drive",
            Self::NotSupportedOnSystem => "not supported on this system yet",
            Self::NotReported => "not reported by the drive",
            Self::Removed => "the drive was removed",
            Self::Asleep => "asleep",
            Self::UnclearSectorCount => "a sector count could not be read reliably",
        }
    }
}

/// One value of a health report: never a made-up number (AC-14.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading<T> {
    Known(T),
    /// Shown as "Not available".
    Missing(Unavailable),
    /// Shown as "Does not apply".
    DoesNotApply,
}

impl<T: Copy> Reading<T> {
    pub fn known(&self) -> Option<T> {
        match self {
            Self::Known(v) => Some(*v),
            _ => None,
        }
    }
}

/// How a physical disk is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiskBus {
    Nvme,
    /// SATA and older ATA.
    Sata,
    Usb,
    Virtual,
    Network,
    Other,
    Unknown,
}

/// The drive's own yes or no about its condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartStatus {
    NoWarning,
    Warning,
}

/// The NVMe critical-warning bits that have a health rule: 0 to 5.
const NVME_KNOWN_WARNINGS: u8 = 0x3F;

/// What one physical disk said.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskHealth {
    /// The number Windows gives the physical disk. Not the serial number.
    pub disk: u32,
    pub bus: DiskBus,
    /// The failure-prediction answer, when there is one the app trusts.
    pub failure_predicted: Option<bool>,
    /// The NVMe critical-warning flags, when the health log was read.
    pub nvme_warning: Option<u8>,
    pub temperature_c: Reading<i16>,
    pub power_on_hours: Reading<u64>,
    /// SSD wear in percent used. May be above 100.
    pub wear_percent: Reading<u32>,
    pub reallocated: Reading<u64>,
    pub pending: Reading<u64>,
    pub uncorrectable: Reading<u64>,
    pub spare_percent: Reading<u32>,
    pub spare_threshold: Reading<u32>,
    pub media_errors: Reading<u64>,
    /// Why there is no health report; `None` when there is one.
    pub unavailable: Option<Unavailable>,
    pub read_at: SystemTime,
}

impl DiskHealth {
    /// A disk with nothing read: every value is missing for `why`.
    pub fn nothing(disk: u32, bus: DiskBus, why: Unavailable) -> Self {
        let m = Reading::Missing(why);
        Self {
            disk,
            bus,
            failure_predicted: None,
            nvme_warning: None,
            temperature_c: Reading::Missing(why),
            power_on_hours: m,
            wear_percent: Reading::Missing(why),
            reallocated: m,
            pending: m,
            uncorrectable: m,
            spare_percent: Reading::Missing(why),
            spare_threshold: Reading::Missing(why),
            media_errors: m,
            unavailable: Some(why),
            read_at: SystemTime::now(),
        }
    }

    /// True when the drive returned a health report (NVMe log or failure-prediction answer).
    pub fn has_report(&self) -> bool {
        self.failure_predicted.is_some() || self.nvme_warning.is_some()
    }

    /// True when NVMe warning bit 6 or 7 is set. They have no health rule (AC-14.23).
    pub fn has_unknown_warning_flag(&self) -> bool {
        self.nvme_warning
            .is_some_and(|f| f & !NVME_KNOWN_WARNINGS != 0)
    }

    /// True when the only warning is bit 6 or 7: the SMART status then says "Unknown warning
    /// flag" without the warning marker.
    pub fn only_unknown_warning_flag(&self) -> bool {
        self.has_unknown_warning_flag()
            && self.failure_predicted != Some(true)
            && self
                .nvme_warning
                .is_some_and(|f| f & NVME_KNOWN_WARNINGS == 0)
    }

    /// The "SMART status" line of the details view. It is [`SmartStatus::Warning`] also for an
    /// unknown flag alone: check [`Self::only_unknown_warning_flag`] first.
    pub fn smart_status(&self) -> Reading<SmartStatus> {
        let warning = match (self.failure_predicted, self.nvme_warning) {
            (None, None) => {
                return Reading::Missing(self.unavailable.unwrap_or(Unavailable::NotReported))
            }
            (predicted, flags) => predicted == Some(true) || flags.is_some_and(|f| f != 0),
        };
        Reading::Known(if warning {
            SmartStatus::Warning
        } else {
            SmartStatus::NoWarning
        })
    }
}

/// The overall health word (AC-14.1). "Checking..." is the UI's state before the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verdict {
    Good,
    Caution,
    Failing,
    NotAvailable,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Good => "Good",
            Self::Caution => "Caution",
            Self::Failing => "Failing",
            Self::NotAvailable => "Not available",
        }
    }
}

/// One rule that matched (`plan\specs.md`, "Verdict rules").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerdictReason {
    FailurePredicted,
    SpareLow,
    ReliabilityReduced,
    ReadOnlyMedia,
    BackupMemoryFailed,
    PersistentMemoryUnreliable,
    TemperatureWarning,
    WearHigh(u32),
    MediaErrors(u64),
    Reallocated(u64),
    Pending(u64),
    Uncorrectable(u64),
    /// Why "Good": a report arrived and no rule matched.
    NoWarnings,
    /// Why "Good" instead of [`Self::NoWarnings`] when NVMe warning bit 6 or 7 is set
    /// (AC-14.23).
    UnknownWarningFlag,
    /// Why "Not available".
    NoReport(Unavailable),
}

impl fmt::Display for VerdictReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FailurePredicted => write!(f, "The drive predicts a failure"),
            Self::SpareLow => write!(f, "Spare capacity is low"),
            Self::ReliabilityReduced => write!(f, "Reliability is reduced"),
            Self::ReadOnlyMedia => write!(f, "The drive has become read-only"),
            Self::BackupMemoryFailed => write!(f, "The backup memory has failed"),
            Self::PersistentMemoryUnreliable => write!(f, "The persistent memory is unreliable"),
            Self::TemperatureWarning => write!(f, "The drive reports a temperature warning"),
            Self::WearHigh(p) => write!(f, "Wear is {p}% used"),
            Self::MediaErrors(n) => write!(f, "Media errors: {n}"),
            Self::Reallocated(n) => write!(f, "Reallocated sectors: {n}"),
            Self::Pending(n) => write!(f, "Pending sectors: {n}"),
            Self::Uncorrectable(n) => write!(f, "Uncorrectable sectors: {n}"),
            Self::NoWarnings => write!(f, "The drive reports no warnings"),
            Self::UnknownWarningFlag => write!(
                f,
                "The drive sets a warning flag this app does not know. No known problem is \
                 reported"
            ),
            Self::NoReport(why) => write!(f, "Not available: {}", why.label()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    pub verdict: Verdict,
    /// Every rule that matched; never empty.
    pub reasons: Vec<VerdictReason>,
}

/// One physical disk of a drive with its verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct AssessedDisk {
    pub health: DiskHealth,
    pub assessment: Assessment,
}

/// The health of one drive letter or mount (AC-14.10).
#[derive(Debug, Clone, PartialEq)]
pub struct DriveHealth {
    /// [`DriveInfo::root`] of the drive.
    pub root: PathBuf,
    /// Empty when the drive was not queried or has no physical disk.
    pub disks: Vec<AssessedDisk>,
    /// The worst verdict of the disks.
    pub verdict: Verdict,
    /// True when a disk of several gave no verdict; the card says so.
    pub incomplete: bool,
    /// Why nothing could be asked at all (no disks).
    pub unavailable: Option<Unavailable>,
}

impl DriveHealth {
    /// True when some disk may report more to an administrator.
    pub fn needs_administrator(&self) -> bool {
        self.disks
            .iter()
            .any(|d| d.health.unavailable == Some(Unavailable::NeedsAdministrator))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HealthEvent {
    Drive(DriveHealth),
    /// Always last.
    Finished,
}

/// Reads drive health in the background (AC-14.6). Call once after the drive list loads and
/// again for "Refresh health". One event per drive, as soon as it is known.
pub trait HealthService: Send + Sync {
    fn read(&self, drives: Vec<DriveInfo>) -> Receiver<HealthEvent>;
}

/// The start screen, carried over a restart as administrator (AC-14.20). It has no field that
/// could start a scan or an export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartScreenState {
    /// Chosen drives and folders, in order.
    pub starts: Vec<PathBuf>,
    pub typed_path: String,
    pub kind: ScanKind,
    pub mode: ScanMode,
    pub include_cloud: bool,
    pub theme: ThemeChoice,
    pub window_size: Option<(u32, u32)>,
    /// The app-data folder of the process that restarted. Only compared, to tell the user
    /// that another account's settings are in use. Never written to.
    pub previous_data_dir: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_parses_units_and_decimals() {
        let f = SizeFilter::parse("1", SizeUnit::KB, "2.5", SizeUnit::MB).unwrap();
        assert_eq!(f.min, Some(1024));
        assert_eq!(f.max, Some(2_621_440));
        assert!(f.is_active());
        assert!(f.matches(1024) && f.matches(2_621_440) && !f.matches(1023));
    }

    #[test]
    fn filter_empty_means_no_limit() {
        let f = SizeFilter::parse(" ", SizeUnit::B, "", SizeUnit::GB).unwrap();
        assert!(!f.is_active());
    }

    #[test]
    fn filter_rejects_text_negative_and_min_above_max() {
        let e = |a: &str, b: &str| SizeFilter::parse(a, SizeUnit::MB, b, SizeUnit::MB).unwrap_err();
        assert_eq!(e("abc", ""), FilterError::NotANumber(FilterField::Min));
        assert_eq!(e("", "-1"), FilterError::NotANumber(FilterField::Max));
        assert_eq!(e("", "inf"), FilterError::NotANumber(FilterField::Max));
        assert_eq!(e("1e3", ""), FilterError::NotANumber(FilterField::Min));
        assert_eq!(e(".", ""), FilterError::NotANumber(FilterField::Min));
        assert_eq!(e("5", "4"), FilterError::MinAboveMax);
        assert_eq!(
            SizeFilter::parse("1", SizeUnit::GB, "1024", SizeUnit::MB)
                .unwrap()
                .min,
            Some(1 << 30)
        );
    }

    #[test]
    fn scan_control_this_and_all() {
        let c = ScanControl::new();
        let t = c.item_token();
        assert!(!c.should_stop(t));
        c.cancel_this();
        assert!(c.should_stop(t));
        let t2 = c.item_token();
        assert!(!c.should_stop(t2), "next item starts clean");
        c.cancel_all();
        assert!(c.should_stop(t2) && c.should_stop(c.item_token()));
    }

    #[test]
    fn labels() {
        assert_eq!(
            PartialReason::NormalModeLimit.label(),
            "partial: normal mode limit"
        );
        assert_eq!(NodeStatus::SkippedCloud.label(), Some("skipped: cloud"));
        assert!(DriveKind::Unknown.behaves_like_hdd() && !DriveKind::Ssd.behaves_like_hdd());
    }
}
