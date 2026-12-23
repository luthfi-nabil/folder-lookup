//! Fake data source for the UI (task B1): the same contract as the real core, on generated
//! data. Nothing here touches the file system; it is deterministic for a given seed.
//!
//! * [`FakeTree`] is a [`ResultsSource`] with up to 1,000,000 entries.
//! * [`FakeScanService`] is a [`ScanService`] that plays a scan: progress, notices, cancel
//!   (this scan and all), a normal-mode limit and a simulated disconnect.
//! * [`FakeHistory`] and [`FakeExport`] answer compare and export questions.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::contract::*;
use super::health;
use super::query::{self, QueryData, QueryIndex};

const MAX_FAKE_DEPTH: u16 = 10;
const BASE_TIME: i64 = 1_700_000_000;

/// How to generate a [`FakeTree`].
#[derive(Debug, Clone)]
pub struct FakeOptions {
    /// Number of entries, root included. Up to 1,000,000 is the target; more is allowed.
    pub entries: usize,
    pub seed: u64,
    pub root_path: PathBuf,
    pub scan_kind: ScanKind,
    pub mode: ScanMode,
    pub state: ResultState,
    pub whole_drive: bool,
}

impl Default for FakeOptions {
    fn default() -> Self {
        Self {
            entries: 100_000,
            seed: 1,
            root_path: PathBuf::from("Fake Drive"),
            scan_kind: ScanKind::Full,
            mode: ScanMode::Normal,
            state: ResultState::Complete,
            whole_drive: false,
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

const WORDS: [&str; 16] = [
    "alpha", "report", "photos", "cache", "backup", "build", "music", "notes", "archive", "video",
    "source", "docs", "temp", "models", "logs", "assets",
];
const EXTS: [&str; 8] = ["txt", "dat", "jpg", "mp4", "log", "zip", "rs", "pdf"];

/// A generated result held in one arena of parallel vectors: integer ids, children stored
/// contiguously, names in one shared string. About 80 bytes per entry.
pub struct FakeTree {
    summary: ResultSummary,
    parent: Vec<NodeId>,
    first_child: Vec<NodeId>,
    child_count: Vec<u32>,
    kind: Vec<NodeKind>,
    status: Vec<NodeStatus>,
    placeholder: Vec<bool>,
    size: Vec<u64>,
    allocated: Vec<u64>,
    items: Vec<u32>,
    modified: Vec<i64>,
    name_start: Vec<u32>,
    names: String,
    root_path: PathBuf,
    /// Same engine as the real core: sort orders are built once, when the tree is made.
    index: QueryIndex,
}

impl FakeTree {
    /// Builds a tree. Entry 0 is the root.
    pub fn generate(opts: &FakeOptions) -> Self {
        let target = opts.entries.max(1);
        let mut rng = Rng(opts.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut t = Self {
            summary: ResultSummary {
                root: 0,
                path: opts.root_path.clone(),
                scan_kind: opts.scan_kind,
                mode: opts.mode,
                state: opts.state,
                approximate: opts.scan_kind == ScanKind::Quick,
                total_size: 0,
                total_allocated: 0,
                file_count: 0,
                folder_count: 0,
                taken_at: SystemTime::now(),
                elapsed: Duration::from_secs(0),
                whole_drive: opts.whole_drive,
                no_access_count: 0,
                skipped_count: 0,
            },
            index: QueryIndex::new(),
            parent: Vec::with_capacity(target),
            first_child: Vec::with_capacity(target),
            child_count: Vec::with_capacity(target),
            kind: Vec::with_capacity(target),
            status: Vec::with_capacity(target),
            placeholder: Vec::with_capacity(target),
            size: Vec::with_capacity(target),
            allocated: Vec::with_capacity(target),
            items: Vec::new(),
            modified: Vec::with_capacity(target),
            name_start: Vec::with_capacity(target + 1),
            names: String::with_capacity(target * 16),
            root_path: opts.root_path.clone(),
        };
        let root_name = opts.root_path.display().to_string();
        t.push(
            0,
            &root_name,
            NodeKind::Folder,
            NodeStatus::Normal,
            false,
            0,
            BASE_TIME,
        );

        let mut depth: Vec<u16> = vec![0];
        let mut i = 0usize;
        while i < t.kind.len() && t.kind.len() < target {
            let expandable = t.kind[i] == NodeKind::Folder
                && t.status[i] == NodeStatus::Normal
                && depth[i] < MAX_FAKE_DEPTH;
            if expandable {
                let want = if i == 0 {
                    40
                } else {
                    1 + rng.below(20) as usize
                };
                let count = want.min(target - t.kind.len());
                t.first_child[i] = t.kind.len() as NodeId;
                t.child_count[i] = count as u32;
                let child_depth = depth[i] + 1;
                for k in 0..count {
                    let id = t.kind.len() as NodeId;
                    t.push_random_child(&mut rng, i as NodeId, id, k, child_depth, i == 0);
                    depth.push(child_depth);
                }
            }
            i += 1;
        }
        t.finish();
        t.index.warm_up(&t);
        t
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        parent: NodeId,
        name: &str,
        kind: NodeKind,
        status: NodeStatus,
        placeholder: bool,
        size: u64,
        modified: i64,
    ) {
        self.parent.push(parent);
        self.first_child.push(0);
        self.child_count.push(0);
        self.kind.push(kind);
        self.status.push(status);
        self.placeholder.push(placeholder);
        self.size.push(size);
        let alloc = if placeholder || size == 0 {
            0
        } else {
            size.div_ceil(4096) * 4096
        };
        self.allocated.push(alloc);
        self.modified.push(modified);
        self.name_start.push(self.names.len() as u32);
        self.names.push_str(name);
    }

    fn push_random_child(
        &mut self,
        rng: &mut Rng,
        parent: NodeId,
        id: NodeId,
        index: usize,
        depth: u16,
        under_root: bool,
    ) {
        let word = WORDS[rng.below(WORDS.len() as u64) as usize];
        let modified = BASE_TIME + rng.below(150_000_000) as i64;
        if under_root && index == 0 {
            return self.push(
                parent,
                "Windows",
                NodeKind::Folder,
                NodeStatus::SkippedProtected,
                false,
                0,
                modified,
            );
        }
        if under_root && index == 1 {
            return self.push(
                parent,
                "OneDrive",
                NodeKind::Folder,
                NodeStatus::SkippedCloud,
                false,
                0,
                modified,
            );
        }
        let roll = rng.below(1000);
        if under_root || (depth < MAX_FAKE_DEPTH && roll < 330) {
            let special = if under_root { 99 } else { rng.below(100) };
            let status = match special {
                0..=1 => NodeStatus::NoAccess,
                2..=3 => NodeStatus::SkippedCloud,
                4 => NodeStatus::SkippedProtected,
                5 => NodeStatus::SkippedLoop,
                _ => NodeStatus::Normal,
            };
            let name = if id % 50_000 == 777 {
                format!("{word}-{id}-{}", "very-long-folder-name-".repeat(14))
            } else {
                format!("{word}-{id}")
            };
            return self.push(parent, &name, NodeKind::Folder, status, false, 0, modified);
        }
        if roll < 350 {
            let name = format!("link-{id}");
            return self.push(
                parent,
                &name,
                NodeKind::Link,
                NodeStatus::Normal,
                false,
                0,
                modified,
            );
        }
        let placeholder = rng.below(50) == 0;
        let exp = rng.below(30);
        let size = if placeholder {
            0
        } else {
            (1u64 << exp) + rng.below(1u64 << exp)
        };
        let name = if id % 50_000 == 777 {
            format!("{word}-{id}-{}.txt", "very-long-file-name-".repeat(14))
        } else if id % 9_973 == 5 {
            format!("{word}-{id}-ünï-文件.{}", EXTS[rng.below(8) as usize])
        } else {
            format!("{word}-{id}.{}", EXTS[rng.below(8) as usize])
        };
        // A placeholder keeps its logical size 0 here; real placeholders report 0 on disk.
        self.push(
            parent,
            &name,
            NodeKind::File,
            NodeStatus::Normal,
            placeholder,
            size,
            modified,
        );
    }

    /// Adds totals bottom-up. Children always have larger ids than their parent.
    fn finish(&mut self) {
        let n = self.kind.len();
        self.name_start.push(self.names.len() as u32);
        self.items = vec![0; n];
        let (mut files, mut folders) = (0u64, 0u64);
        for i in (1..n).rev() {
            let p = self.parent[i] as usize;
            self.size[p] += self.size[i];
            self.allocated[p] += self.allocated[i];
            self.items[p] += self.items[i] + 1;
        }
        for k in &self.kind {
            match k {
                NodeKind::File => files += 1,
                NodeKind::Folder => folders += 1,
                NodeKind::Link => {}
            }
        }
        self.summary.total_size = self.size[0];
        self.summary.total_allocated = self.allocated[0];
        self.summary.file_count = files;
        self.summary.folder_count = folders;
        for s in &self.status {
            match s {
                NodeStatus::Normal => {}
                NodeStatus::NoAccess => self.summary.no_access_count += 1,
                _ => self.summary.skipped_count += 1,
            }
        }
    }

    /// Number of entries, root included.
    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_empty()
    }

    fn name(&self, id: NodeId) -> &str {
        let i = id as usize;
        &self.names[self.name_start[i] as usize..self.name_start[i + 1] as usize]
    }

    fn info(&self, id: NodeId) -> Option<NodeInfo> {
        let i = id as usize;
        if i >= self.kind.len() {
            return None;
        }
        Some(NodeInfo {
            id,
            parent: (i != 0).then_some(self.parent[i]),
            name: self.name(id).to_owned(),
            kind: self.kind[i],
            status: self.status[i],
            size: self.size[i],
            allocated: self.allocated[i],
            item_count: u64::from(self.items[i]),
            modified: Some(self.modified[i]),
            link_target: (self.kind[i] == NodeKind::Link)
                .then(|| PathBuf::from("target").join(format!("target-{id}"))),
            cloud_placeholder: self.placeholder[i],
        })
    }

    fn children(&self, id: NodeId) -> Range<NodeId> {
        let i = id as usize;
        let first = self.first_child[i];
        first..first + self.child_count[i]
    }
}

impl QueryData for FakeTree {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn parent_of(&self, id: NodeId) -> NodeId {
        self.parent[id as usize]
    }
    fn children_of(&self, id: NodeId) -> Range<NodeId> {
        self.children(id)
    }
    fn name_of(&self, id: NodeId) -> &str {
        self.name(id)
    }
    fn size_of(&self, id: NodeId) -> u64 {
        self.size[id as usize]
    }
    fn items_of(&self, id: NodeId) -> u64 {
        u64::from(self.items[id as usize])
    }
    fn modified_of(&self, id: NodeId) -> i64 {
        self.modified[id as usize]
    }
    fn node_info(&self, id: NodeId) -> Option<NodeInfo> {
        self.info(id)
    }
}

impl ResultsSource for FakeTree {
    fn summary(&self) -> ResultSummary {
        self.summary.clone()
    }

    fn node(&self, id: NodeId) -> Option<NodeInfo> {
        self.info(id)
    }

    fn full_path(&self, id: NodeId) -> Option<String> {
        if id as usize >= self.len() {
            return None;
        }
        let mut names = Vec::new();
        let mut cur = id;
        while cur != 0 {
            names.push(self.name(cur));
            cur = self.parent[cur as usize];
        }
        let mut p = self.root_path.clone();
        for n in names.iter().rev() {
            p.push(n);
        }
        Some(p.to_string_lossy().into_owned())
    }

    fn breadcrumb(&self, id: NodeId) -> Vec<Crumb> {
        let mut out = Vec::new();
        if id as usize >= self.len() {
            return out;
        }
        let mut cur = id;
        loop {
            out.push(Crumb {
                id: cur,
                name: self.name(cur).to_owned(),
            });
            if cur == 0 {
                break;
            }
            cur = self.parent[cur as usize];
        }
        out.reverse();
        out
    }

    fn query(&self, req: &QueryRequest, cancel: &CancelFlag) -> Result<QueryView, CoreError> {
        self.index.query(self, req, cancel)
    }

    fn rows(&self, view: &QueryView, range: Range<usize>) -> Vec<Row> {
        query::rows(self, view, range)
    }

    fn memory_bytes(&self) -> u64 {
        let n = self.len() as u64;
        // ids, counts, sizes, times, name offsets, one byte each for kind/status/placeholder
        n * (4 + 4 + 4 + 1 + 1 + 1 + 8 + 8 + 4 + 8 + 4)
            + self.names.len() as u64
            + self.index.memory_bytes()
    }
}

// ---------------------------------------------------------------------------
// Fake scan service
// ---------------------------------------------------------------------------

/// How the fake scan behaves.
#[derive(Debug, Clone)]
pub struct FakeScanConfig {
    /// Entries in each finished result.
    pub entries: usize,
    /// Progress steps per queue item.
    pub steps: usize,
    /// Pause between steps. `Duration::ZERO` for tests.
    pub step_delay: Duration,
    /// Simulate a disconnect halfway through this queue item.
    pub disconnect_item: Option<usize>,
    /// Raise the 2 GB memory warning halfway through every item.
    pub memory_warning: bool,
}

impl Default for FakeScanConfig {
    fn default() -> Self {
        Self {
            entries: 1_000_000,
            steps: 50,
            step_delay: Duration::from_millis(40),
            disconnect_item: None,
            memory_warning: false,
        }
    }
}

/// Plays a scan on a background thread and ends each item with a [`FakeTree`].
#[derive(Debug, Clone, Default)]
pub struct FakeScanService {
    pub config: FakeScanConfig,
}

impl FakeScanService {
    pub fn new(config: FakeScanConfig) -> Self {
        Self { config }
    }
}

impl ScanService for FakeScanService {
    fn start(&self, request: ScanRequest) -> Result<ScanHandle, CoreError> {
        if request.starts.is_empty() {
            return Err(CoreError::InvalidInput(
                "Add a drive or folder to scan.".into(),
            ));
        }
        let (tx, rx) = mpsc::channel();
        let control = Arc::new(ScanControl::new());
        let cfg = self.config.clone();
        let ctl = Arc::clone(&control);
        std::thread::spawn(move || run_fake_queue(&cfg, &request, &ctl, &tx));
        Ok(ScanHandle {
            events: rx,
            control,
        })
    }
}

fn run_fake_queue(
    cfg: &FakeScanConfig,
    req: &ScanRequest,
    ctl: &ScanControl,
    tx: &mpsc::Sender<ScanEvent>,
) {
    let total = req.starts.len();
    let opts = &req.options;
    for (index, path) in req.starts.iter().enumerate() {
        if ctl.all_cancelled() {
            break;
        }
        let token = ctl.item_token();
        let started = Instant::now();
        let _ = tx.send(ScanEvent::ItemStarted {
            index,
            total,
            path: path.clone(),
            drive_kind: DriveKind::Ssd,
        });
        // Normal mode stops a full scan at the item limit.
        let limit = (opts.kind == ScanKind::Full && opts.mode == ScanMode::Normal)
            .then_some(NORMAL_MODE_ITEM_LIMIT as usize);
        let goal = limit.map_or(cfg.entries, |l| l.min(cfg.entries));
        let mut reached = 0usize;
        let mut state = if limit.is_some_and(|l| cfg.entries > l) {
            ResultState::Partial(PartialReason::NormalModeLimit)
        } else {
            ResultState::Complete
        };
        let steps = cfg.steps.max(1);
        let mut noticed = false;
        for step in 1..=steps {
            if ctl.should_stop(token) {
                state = ResultState::Partial(PartialReason::Cancelled);
                break;
            }
            if !cfg.step_delay.is_zero() {
                std::thread::sleep(cfg.step_delay);
            }
            reached = goal * step / steps;
            let _ = tx.send(ScanEvent::Progress(ScanProgress {
                item_index: index,
                item_total: total,
                files: (reached as u64) * 4 / 5,
                folders: (reached as u64) / 5,
                bytes: (reached as u64) * 50_000,
                current_folder: path.join(format!("folder-{step}")),
                elapsed: started.elapsed(),
            }));
            if limit.is_some() && !noticed && reached as u64 >= NORMAL_MODE_NOTICE_ITEMS {
                noticed = true;
                let _ = tx.send(ScanEvent::Notice {
                    index,
                    notice: ScanNotice::NearNormalLimit {
                        items: reached as u64,
                        limit: NORMAL_MODE_ITEM_LIMIT,
                    },
                });
            }
            if step == steps / 2 {
                if cfg.memory_warning {
                    let _ = tx.send(ScanEvent::Notice {
                        index,
                        notice: ScanNotice::MemoryWarning {
                            bytes: MEMORY_WARNING_BYTES,
                        },
                    });
                }
                if cfg.disconnect_item == Some(index) {
                    let _ = tx.send(ScanEvent::DriveDisconnected {
                        index,
                        drive: path.clone(),
                        at: SystemTime::now(),
                    });
                    state = ResultState::Partial(PartialReason::Disconnected);
                    break;
                }
            }
        }
        // Partial results keep what was found so far.
        let kept = if matches!(state, ResultState::Partial(PartialReason::NormalModeLimit)) {
            goal
        } else {
            reached.max(1)
        };
        let tree = FakeTree::generate(&FakeOptions {
            entries: kept,
            seed: index as u64 + 1,
            root_path: path.clone(),
            scan_kind: opts.kind,
            mode: opts.mode,
            state,
            whole_drive: path.parent().is_none(),
        });
        let mut summary = tree.summary();
        summary.elapsed = started.elapsed();
        let source: Arc<dyn ResultsSource> = Arc::new(tree);
        let _ = tx.send(ScanEvent::ItemFinished {
            index,
            result: ScanResult { summary, source },
        });
    }
    let _ = tx.send(ScanEvent::Finished {
        cancelled_all: ctl.all_cancelled(),
    });
}

// ---------------------------------------------------------------------------
// Fake history and export
// ---------------------------------------------------------------------------

/// Three saved versions for any path, and a small deterministic comparison.
#[derive(Debug, Clone, Copy, Default)]
pub struct FakeHistory;

impl FakeHistory {
    fn version(path: &Path, id: u64) -> VersionInfo {
        VersionInfo {
            id,
            path: path.to_path_buf(),
            taken_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + id * 86_400 * 7),
            total_size: 10_000_000_000 + id * 750_000_000,
            item_count: 120_000 + id * 3_000,
        }
    }
}

impl HistoryService for FakeHistory {
    fn versions(&self, path: &Path) -> Result<Vec<VersionInfo>, CoreError> {
        Ok((1..=KEPT_VERSIONS as u64)
            .rev()
            .map(|id| Self::version(path, id))
            .collect())
    }

    fn compare(&self, req: &CompareRequest) -> Result<CompareResult, CoreError> {
        for id in [req.older, req.newer] {
            if !(1..=KEPT_VERSIONS as u64).contains(&id) {
                return Err(CoreError::UnknownVersion(id));
            }
        }
        if req.older == req.newer {
            return Err(CoreError::NeedTwoVersions);
        }
        let base = req.path.to_string_lossy().into_owned();
        let row = |name: &str, kind, change, old: Option<u64>, new: Option<u64>| CompareRow {
            path: Path::new(&base).join(name).to_string_lossy().into_owned(),
            kind,
            change,
            old_size: old,
            new_size: new,
            delta: new.unwrap_or(0) as i64 - old.unwrap_or(0) as i64,
        };
        let rows = vec![
            row(
                "projects",
                NodeKind::Folder,
                ChangeKind::Changed,
                Some(4_000_000_000),
                Some(4_900_000_000),
            ),
            row(
                "projects/new-build.zip",
                NodeKind::File,
                ChangeKind::New,
                None,
                Some(800_000_000),
            ),
            row(
                "old-backup",
                NodeKind::Folder,
                ChangeKind::Removed,
                Some(1_200_000_000),
                None,
            ),
        ];
        let total_delta = rows.iter().map(|r| r.delta).sum();
        Ok(CompareResult {
            older: Self::version(&req.path, req.older),
            newer: Self::version(&req.path, req.newer),
            rows,
            total_delta,
        })
    }
}

/// Export that checks the destination against given scanned roots and reports success
/// without writing anything.
#[derive(Debug, Clone, Default)]
pub struct FakeExport {
    pub scanned_roots: Vec<PathBuf>,
    /// The scan was a whole drive: a location on it is allowed after a notice.
    pub whole_drive: bool,
    pub rows: u64,
}

impl ExportService for FakeExport {
    fn check_destination(&self, destination: &Path) -> Result<DestinationCheck, CoreError> {
        if self
            .scanned_roots
            .iter()
            .any(|r| destination.starts_with(r))
        {
            if self.whole_drive {
                return Ok(DestinationCheck::AllowedAfterNotice(
                    "This location is on the drive you scanned. The new file will change that drive."
                        .into(),
                ));
            }
            return Err(CoreError::InsideScannedFolder(destination.to_path_buf()));
        }
        Ok(DestinationCheck::Allowed)
    }

    fn export(&self, req: &ExportRequest) -> Result<ExportReport, CoreError> {
        self.check_destination(&req.destination)?;
        Ok(ExportReport {
            path: req.destination.clone(),
            rows: self.rows,
        })
    }
}

/// Convenience for the UI: a ready tree behind the contract trait.
pub fn fake_source(entries: usize) -> Arc<dyn ResultsSource> {
    Arc::new(FakeTree::generate(&FakeOptions {
        entries,
        ..FakeOptions::default()
    }))
}

/// A set helper for tests and the UI: ids of the root's children, to open a first level.
pub fn root_children(tree: &FakeTree) -> HashSet<NodeId> {
    tree.children(0).collect()
}

// ---------------------------------------------------------------------------
// Fake drive health (F14), so every state of the health UI can be built and tried
// ---------------------------------------------------------------------------

/// How many scripted states [`fake_drive_health`] has.
pub const FAKE_HEALTH_CASES: usize = 10;

fn fake_nvme(disk: u32) -> DiskHealth {
    let mut h = DiskHealth::nothing(disk, DiskBus::Nvme, Unavailable::NotReported);
    h.nvme_warning = Some(0);
    h.unavailable = None;
    h.temperature_c = Reading::Known(38);
    h.power_on_hours = Reading::Known(4_210);
    h.wear_percent = Reading::Known(3);
    h.spare_percent = Reading::Known(100);
    h.spare_threshold = Reading::Known(10);
    h.media_errors = Reading::Known(0);
    h.reallocated = Reading::DoesNotApply;
    h.pending = Reading::DoesNotApply;
    h.uncorrectable = Reading::DoesNotApply;
    h
}

fn fake_silent(disk: u32, bus: DiskBus, why: Unavailable) -> DiskHealth {
    let mut h = DiskHealth::nothing(disk, bus, why);
    h.spare_percent = Reading::DoesNotApply;
    h.spare_threshold = Reading::DoesNotApply;
    h.media_errors = Reading::DoesNotApply;
    h
}

/// Scripted state number `case % FAKE_HEALTH_CASES` for the drive at `root`: good, caution,
/// failing, needs administrator, not supported, did not answer, asleep, network, two disks
/// with one silent, and partly available (values but no verdict).
pub fn fake_drive_health(root: PathBuf, case: usize) -> DriveHealth {
    let case = case % FAKE_HEALTH_CASES;
    let disk = case as u32;
    let disks = match case {
        0 => vec![fake_nvme(disk)],
        1 => {
            let mut h = fake_nvme(disk);
            h.wear_percent = Reading::Known(93);
            h.media_errors = Reading::Known(2);
            vec![h]
        }
        2 => {
            let mut h = fake_nvme(disk);
            h.nvme_warning = Some(0b0000_0101);
            h.spare_percent = Reading::Known(4);
            vec![h]
        }
        3 => vec![fake_silent(
            disk,
            DiskBus::Sata,
            Unavailable::NeedsAdministrator,
        )],
        4 => vec![fake_silent(disk, DiskBus::Usb, Unavailable::NotSupported)],
        5 => vec![fake_silent(disk, DiskBus::Unknown, Unavailable::NoAnswer)],
        6 => vec![fake_silent(disk, DiskBus::Sata, Unavailable::Asleep)],
        7 => return health::not_queried(root, Unavailable::NetworkOrCloud),
        8 => vec![
            fake_nvme(disk),
            fake_silent(disk + 1, DiskBus::Virtual, Unavailable::VirtualDisk),
        ],
        _ => {
            let mut h = fake_silent(disk, DiskBus::Sata, Unavailable::NotReported);
            h.temperature_c = Reading::Known(31);
            h.power_on_hours = Reading::Known(18_002);
            h.reallocated = Reading::Known(0);
            h.wear_percent = Reading::DoesNotApply;
            vec![h]
        }
    };
    health::combine(root, disks)
}

/// A [`HealthService`] that answers with the scripted states, one drive after another.
#[derive(Debug, Clone)]
pub struct FakeHealthService {
    /// The wait before each drive's answer, to show "Checking...".
    pub delay: Duration,
    /// The state of the first drive; the next drive gets the next one.
    pub first_case: usize,
}

impl Default for FakeHealthService {
    fn default() -> Self {
        Self {
            delay: Duration::from_millis(400),
            first_case: 0,
        }
    }
}

impl HealthService for FakeHealthService {
    fn read(&self, drives: Vec<DriveInfo>) -> Receiver<HealthEvent> {
        let (tx, rx) = std::sync::mpsc::channel();
        let me = self.clone();
        std::thread::spawn(move || {
            for (i, drive) in drives.into_iter().enumerate() {
                std::thread::sleep(me.delay);
                let health = fake_drive_health(drive.root, me.first_case + i);
                if tx.send(HealthEvent::Drive(health)).is_err() {
                    return;
                }
            }
            let _ = tx.send(HealthEvent::Finished);
        });
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
        a.chars()
            .flat_map(char::to_lowercase)
            .cmp(b.chars().flat_map(char::to_lowercase))
    }

    use std::sync::mpsc::channel;

    fn tree(n: usize) -> FakeTree {
        FakeTree::generate(&FakeOptions {
            entries: n,
            ..FakeOptions::default()
        })
    }

    fn no_cancel() -> CancelFlag {
        CancelFlag::new()
    }

    #[test]
    fn fake_health_covers_every_verdict() {
        let all: Vec<_> = (0..FAKE_HEALTH_CASES)
            .map(|c| fake_drive_health(PathBuf::from("X"), c))
            .collect();
        for v in [
            Verdict::Good,
            Verdict::Caution,
            Verdict::Failing,
            Verdict::NotAvailable,
        ] {
            assert!(all.iter().any(|d| d.verdict == v), "{v:?}");
        }
        assert!(all.iter().any(DriveHealth::needs_administrator));
        assert!(all.iter().any(|d| d.incomplete));
        let service = FakeHealthService {
            delay: Duration::ZERO,
            first_case: 0,
        };
        let drive = DriveInfo {
            root: PathBuf::from("X"),
            label: None,
            kind: DriveKind::Ssd,
            total_bytes: 1,
            free_bytes: 1,
        };
        let events: Vec<_> = service.read(vec![drive]).iter().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1], HealthEvent::Finished);
    }

    #[test]
    fn generates_requested_size_with_consistent_totals() {
        let t = tree(20_000);
        assert_eq!(t.len(), 20_000);
        let s = t.summary();
        assert_eq!(s.total_size, t.node(0).unwrap().size);
        assert_eq!(t.node(0).unwrap().item_count, 19_999);
        // Folder size equals the sum of its children.
        for id in 0..t.len() as NodeId {
            let sum: u64 = t.children(id).map(|c| t.size[c as usize]).sum();
            if t.kind[id as usize] == NodeKind::Folder && t.child_count[id as usize] > 0 {
                assert_eq!(t.size[id as usize], sum, "node {id}");
            }
        }
        assert!(t.memory_bytes() > 0);
    }

    #[test]
    fn same_seed_same_tree() {
        let (a, b) = (tree(5_000), tree(5_000));
        assert_eq!(a.size, b.size);
        assert_eq!(a.names, b.names);
    }

    #[test]
    fn special_entries_exist() {
        let t = tree(60_000);
        let kinds: HashSet<_> = t.status.iter().copied().collect();
        assert!(kinds.contains(&NodeStatus::SkippedProtected));
        assert!(kinds.contains(&NodeStatus::SkippedCloud));
        assert!(kinds.contains(&NodeStatus::NoAccess));
        assert!(t.kind.contains(&NodeKind::Link));
        assert!(t.placeholder.iter().any(|p| *p));
        assert!(
            t.node(777).unwrap().name.len() > 260,
            "long name kept in full"
        );
        let link = (0..t.len() as NodeId)
            .find(|i| t.kind[*i as usize] == NodeKind::Link)
            .unwrap();
        assert!(t.node(link).unwrap().link_target.is_some());
    }

    #[test]
    fn tree_view_shows_root_children_then_expanded() {
        let t = tree(5_000);
        let mut req = QueryRequest::new(0);
        let v = t.query(&req, &no_cancel()).unwrap();
        assert!(!v.flat);
        assert_eq!(v.len(), 40);
        assert!(v.depths.iter().all(|d| *d == 0));
        let open = v
            .ids
            .iter()
            .copied()
            .find(|i| t.child_count[*i as usize] > 0)
            .unwrap();
        req.expanded.insert(open);
        let v2 = t.query(&req, &no_cancel()).unwrap();
        assert_eq!(v2.len(), 40 + t.child_count[open as usize] as usize);
        let pos = v2.ids.iter().position(|i| *i == open).unwrap();
        assert_eq!(v2.depths[pos + 1], 1);
        let rows = t.rows(&v2, pos..pos + 2);
        assert!(rows[0].expanded && rows[0].has_children);
        assert_eq!(rows[1].depth, 1);
        assert!((0.0..=1.0).contains(&rows[1].percent_of_parent));
    }

    #[test]
    fn sort_all_keys_both_directions() {
        let t = tree(3_000);
        for key in [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ] {
            for dir in [SortDirection::Ascending, SortDirection::Descending] {
                let mut req = QueryRequest::new(0);
                req.sort = key;
                req.direction = dir;
                let v = t.query(&req, &no_cancel()).unwrap();
                let rows = t.rows(&v, 0..v.len());
                for w in rows.windows(2) {
                    let (a, b) = (&w[0].info, &w[1].info);
                    let o = match key {
                        SortKey::Name => cmp_ignore_case(&a.name, &b.name),
                        SortKey::Size => a.size.cmp(&b.size),
                        SortKey::ItemCount => a.item_count.cmp(&b.item_count),
                        SortKey::Modified => a.modified.cmp(&b.modified),
                    };
                    let ok = if dir == SortDirection::Ascending {
                        o != Ordering::Greater
                    } else {
                        o != Ordering::Less
                    };
                    assert!(ok, "{key:?} {dir:?}");
                }
            }
        }
    }

    #[test]
    fn search_and_filter_make_a_flat_list() {
        let t = tree(10_000);
        let mut req = QueryRequest::new(0);
        req.search = "REPORT".into();
        let v = t.query(&req, &no_cancel()).unwrap();
        assert!(v.flat && !v.is_empty());
        for r in t.rows(&v, 0..v.len()) {
            assert!(r.info.name.to_lowercase().contains("report"));
            assert_eq!(r.depth, 0);
        }
        req.size = SizeFilter {
            min: Some(1 << 20),
            max: Some(1 << 24),
        };
        let v = t.query(&req, &no_cancel()).unwrap();
        for r in t.rows(&v, 0..v.len()) {
            assert!(r.info.size >= 1 << 20 && r.info.size <= 1 << 24);
        }
        let mut none = QueryRequest::new(0);
        none.search = "zzzz-no-such-name".into();
        assert!(t.query(&none, &no_cancel()).unwrap().is_empty());
    }

    #[test]
    fn breadcrumb_and_paths() {
        let t = tree(2_000);
        let deep = (1..t.len() as NodeId)
            .rev()
            .find(|i| t.parent[*i as usize] != 0)
            .unwrap();
        let crumbs = t.breadcrumb(deep);
        assert_eq!(crumbs.first().unwrap().id, 0);
        assert_eq!(crumbs.last().unwrap().id, deep);
        let path = t.full_path(deep).unwrap();
        assert!(path.starts_with("Fake Drive") && path.ends_with(&t.node(deep).unwrap().name));
        assert!(t.full_path(u32::MAX).is_none() && t.node(u32::MAX).is_none());
    }

    #[test]
    fn cancelled_query_stops() {
        let t = tree(50_000);
        let c = CancelFlag::new();
        c.cancel();
        let mut req = QueryRequest::new(0);
        req.search = "a".into();
        assert_eq!(t.query(&req, &c).unwrap_err(), CoreError::Cancelled);
    }

    #[test]
    fn runner_newest_request_wins() {
        let src: Arc<dyn ResultsSource> = Arc::new(tree(20_000));
        let mut runner = QueryRunner::new();
        let (tx, rx) = channel();
        let mut last = 0;
        for s in ["a", "ab", "abc"] {
            let mut req = QueryRequest::new(0);
            req.search = s.into();
            last = runner.submit(Arc::clone(&src), req, tx.clone());
        }
        assert_eq!(last, 3);
        let mut got_last = false;
        for _ in 0..3 {
            let r = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            if r.request_id == last {
                assert!(r.result.is_ok());
                got_last = true;
            }
        }
        assert!(got_last);
    }

    #[test]
    fn million_entries_build_and_query() {
        let t = tree(1_000_000);
        assert_eq!(t.len(), 1_000_000);
        let mut req = QueryRequest::new(0);
        req.sort = SortKey::Size;
        req.direction = SortDirection::Descending;
        req.search = "a".into();
        let v = t.query(&req, &no_cancel()).unwrap();
        assert!(v.len() > 100_000);
        assert_eq!(
            t.rows(&v, v.len() - 2..v.len() + 50).len(),
            2,
            "range is clamped"
        );
    }

    fn drain(h: &ScanHandle) -> Vec<ScanEvent> {
        let mut v = Vec::new();
        loop {
            let e = h
                .events
                .recv_timeout(Duration::from_secs(20))
                .expect("event");
            let done = matches!(e, ScanEvent::Finished { .. });
            v.push(e);
            if done {
                return v;
            }
        }
    }

    fn quick(entries: usize) -> FakeScanService {
        FakeScanService::new(FakeScanConfig {
            entries,
            steps: 10,
            step_delay: Duration::ZERO,
            ..FakeScanConfig::default()
        })
    }

    fn req(n: usize, kind: ScanKind, mode: ScanMode) -> ScanRequest {
        ScanRequest {
            starts: (0..n)
                .map(|i| PathBuf::from(format!("start-{i}")))
                .collect(),
            options: ScanOptions::new(kind, mode),
        }
    }

    #[test]
    fn scan_runs_queue_in_order() {
        let h = quick(2_000)
            .start(req(2, ScanKind::Full, ScanMode::Performance))
            .unwrap();
        let ev = drain(&h);
        let finished: Vec<usize> = ev
            .iter()
            .filter_map(|e| {
                if let ScanEvent::ItemFinished { index, result } = e {
                    assert_eq!(result.summary.state, ResultState::Complete);
                    assert!(!result.summary.approximate);
                    Some(*index)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(finished, vec![0, 1]);
        assert!(matches!(
            ev.last(),
            Some(ScanEvent::Finished {
                cancelled_all: false
            })
        ));
        assert!(ev.iter().any(|e| matches!(e, ScanEvent::Progress(_))));
    }

    #[test]
    fn quick_scan_is_approximate() {
        let h = quick(500)
            .start(req(1, ScanKind::Quick, ScanMode::Normal))
            .unwrap();
        let ev = drain(&h);
        let ok = ev.iter().any(
            |e| matches!(e, ScanEvent::ItemFinished { result, .. } if result.summary.approximate),
        );
        assert!(ok);
    }

    #[test]
    fn normal_mode_limit_and_notice() {
        let h = quick(600_000)
            .start(req(1, ScanKind::Full, ScanMode::Normal))
            .unwrap();
        let ev = drain(&h);
        assert!(ev.iter().any(|e| matches!(
            e,
            ScanEvent::Notice {
                notice: ScanNotice::NearNormalLimit { .. },
                ..
            }
        )));
        let r = ev
            .iter()
            .find_map(|e| {
                if let ScanEvent::ItemFinished { result, .. } = e {
                    Some(result)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            r.summary.state,
            ResultState::Partial(PartialReason::NormalModeLimit)
        );
        assert_eq!(
            r.source.node(0).unwrap().item_count,
            NORMAL_MODE_ITEM_LIMIT - 1
        );
    }

    #[test]
    fn cancel_all_keeps_partial_and_stops_queue() {
        let svc = FakeScanService::new(FakeScanConfig {
            entries: 4_000,
            steps: 200,
            step_delay: Duration::from_millis(5),
            ..FakeScanConfig::default()
        });
        let h = svc
            .start(req(3, ScanKind::Full, ScanMode::Performance))
            .unwrap();
        h.cancel_all();
        let ev = drain(&h);
        let n = ev
            .iter()
            .filter(|e| matches!(e, ScanEvent::ItemFinished { .. }))
            .count();
        assert!(n <= 1);
        assert!(matches!(
            ev.last(),
            Some(ScanEvent::Finished {
                cancelled_all: true
            })
        ));
    }

    #[test]
    fn cancel_this_moves_to_next_item() {
        let svc = FakeScanService::new(FakeScanConfig {
            entries: 3_000,
            steps: 400,
            step_delay: Duration::from_millis(5),
            ..FakeScanConfig::default()
        });
        let h = svc
            .start(req(2, ScanKind::Full, ScanMode::Performance))
            .unwrap();
        // Wait for the first progress, then cancel only the current item.
        loop {
            if matches!(
                h.events.recv_timeout(Duration::from_secs(10)).unwrap(),
                ScanEvent::Progress(_)
            ) {
                break;
            }
        }
        h.cancel_this();
        let ev = drain(&h);
        let results: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let ScanEvent::ItemFinished { index, result } = e {
                    Some((*index, result.summary.state))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results[0],
            (0, ResultState::Partial(PartialReason::Cancelled))
        );
        assert_eq!(results[1], (1, ResultState::Complete));
        assert!(matches!(
            ev.last(),
            Some(ScanEvent::Finished {
                cancelled_all: false
            })
        ));
    }

    #[test]
    fn disconnect_marks_partial_and_moves_on() {
        let svc = FakeScanService::new(FakeScanConfig {
            entries: 1_000,
            steps: 10,
            step_delay: Duration::ZERO,
            disconnect_item: Some(0),
            ..FakeScanConfig::default()
        });
        let h = svc
            .start(req(2, ScanKind::Full, ScanMode::Performance))
            .unwrap();
        let ev = drain(&h);
        assert!(ev
            .iter()
            .any(|e| matches!(e, ScanEvent::DriveDisconnected { index: 0, .. })));
        let states: Vec<_> = ev
            .iter()
            .filter_map(|e| {
                if let ScanEvent::ItemFinished { result, .. } = e {
                    Some(result.summary.state)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            states,
            vec![
                ResultState::Partial(PartialReason::Disconnected),
                ResultState::Complete
            ]
        );
    }

    #[test]
    fn empty_queue_is_an_error() {
        let r = quick(10).start(ScanRequest {
            starts: vec![],
            options: ScanOptions::new(ScanKind::Full, ScanMode::Normal),
        });
        assert!(matches!(r, Err(CoreError::InvalidInput(_))));
    }

    #[test]
    fn history_compare_and_export_rules() {
        let h = FakeHistory;
        let v = h.versions(Path::new("x")).unwrap();
        assert_eq!(v.len(), KEPT_VERSIONS);
        assert!(v[0].id > v[2].id, "newest first");
        let c = h
            .compare(&CompareRequest {
                path: "x".into(),
                older: 1,
                newer: 3,
            })
            .unwrap();
        assert!(c.rows.iter().any(|r| r.change == ChangeKind::New));
        assert!(c.rows.iter().any(|r| r.change == ChangeKind::Removed));
        assert_eq!(c.total_delta, c.rows.iter().map(|r| r.delta).sum::<i64>());
        assert_eq!(
            h.compare(&CompareRequest {
                path: "x".into(),
                older: 2,
                newer: 2
            })
            .unwrap_err(),
            CoreError::NeedTwoVersions
        );

        let e = FakeExport {
            scanned_roots: vec![PathBuf::from("scanned")],
            whole_drive: false,
            rows: 5,
        };
        assert!(matches!(
            e.check_destination(Path::new("scanned").join("a.csv").as_path()),
            Err(CoreError::InsideScannedFolder(_))
        ));
        assert_eq!(
            e.check_destination(Path::new("elsewhere/a.csv")).unwrap(),
            DestinationCheck::Allowed
        );
        let d = FakeExport {
            whole_drive: true,
            ..e
        };
        assert!(matches!(
            d.check_destination(Path::new("scanned").join("a.csv").as_path()),
            Ok(DestinationCheck::AllowedAfterNotice(_))
        ));
    }
}
