//! The full scan of one start point (task B5, with the limits of B6 and the disconnect rule of
//! B7).
//!
//! [`scan_item`] reads one folder tree into a [`ScanTree`]:
//!
//! * A pool of worker threads lists folders (one call per folder through [`DirReader`]) and adds
//!   each listing to the shared tree under one lock. Folders wait in a stack, so each thread
//!   keeps working near the folder it just read.
//! * Sizes are the logical and the allocated size from the listing. Hard links count once: the
//!   first name of a file keeps the size, the other names get 0. Because a listing can show a
//!   stale size for the second name, the size of every hard-link group is read again from the
//!   file itself after the walk (AC-3.2).
//! * Links (symlinks, junctions, mount points) are listed with their target and never followed
//!   (AC-5.6). A set of visited folder identities is the safety net behind that rule: a folder
//!   reached twice is listed as "skipped: loop". Folders deeper than [`MAX_DEPTH`] levels are
//!   listed the same way.
//! * Folders that cannot be opened are listed as "no access" (AC-2.3). Files and folders that
//!   vanish or change during the scan are ignored (AC-3.3).
//! * Scope rules ([`ScopeRules`]) list protected and cloud folders without reading them.
//! * The limits of normal mode and the memory rules (B6) stop the scan cleanly, keeping the
//!   tree and marking it partial. So does "Cancel" and a drive that disappears (B7).
//! * The calling thread sends [`ScanEvent::Progress`] at most once per [`PROGRESS_INTERVAL`].
//!
//! A quick scan (task B8) is the same walk, made lighter and approximate: no hard-link list and no
//! re-read of hard-link sizes (a file with several names is counted under each name), and no
//! allocated size (it is set to the logical size, except for cloud placeholders, which stay 0).
//! Everything else is the same: scope rules, links, loops, "no access", cancel, disconnect, and
//! memory rules. The item limit never applies to it ([`modes::plan`]).
//!
//! The scan only reads directory metadata. It never opens, runs or changes a scanned file.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use super::contract::{
    CoreError, ItemToken, NodeId, NodeKind, NodeStatus, PartialReason, ResultState, ScanControl,
    ScanEvent, ScanKind, ScanMode, ScanNotice, ScanProgress, MAX_DEPTH, PROGRESS_INTERVAL,
};
use super::modes::{ItemBudget, Limits, MemoryGuard, MemoryStatus, ModePlan};
use super::scope::{ScopeDecision, ScopeRules};
use super::tree::{FinishInfo, NewEntry, ScanTree};
use crate::platform::{DirReader, RawEntry, RawKind};

/// Everything fixed for one queue item.
pub struct ItemParams<'a> {
    pub reader: &'a dyn DirReader,
    pub scope: ScopeRules,
    pub plan: ModePlan,
    pub limits: Limits,
    pub kind: ScanKind,
    pub mode: ScanMode,
    /// The start point is the top of a drive (affects where the CSV may be saved, AC-9.5).
    pub whole_drive: bool,
    /// Bytes already held by results that are still alive (finished items of this queue, and
    /// whatever the caller says it keeps). The memory warning and the hard cap count them with
    /// the tree of this item, so the cap covers the whole queue (I4).
    pub held_bytes: u64,
    /// Position in the queue, for the events.
    pub index: usize,
    pub total: usize,
}

/// What the item may talk to: cancel buttons and the event stream.
pub struct ItemEnv<'a> {
    pub control: &'a ScanControl,
    pub token: ItemToken,
    pub events: &'a Sender<ScanEvent>,
}

/// The end of one item: the tree (finished) and how it ended.
pub struct ItemOutcome {
    pub tree: ScanTree,
    pub state: ResultState,
    /// When the drive was found missing, for the alert (AC-11.2).
    pub disconnected_at: Option<SystemTime>,
}

const STOP_NONE: u8 = 0;
const STOP_CANCELLED: u8 = 1;
const STOP_LIMIT: u8 = 2;
const STOP_MEMORY: u8 = 3;
const STOP_DISCONNECTED: u8 = 4;

/// Bytes counted per hard-link candidate and per visited folder, for the memory rules.
const CANDIDATE_BYTES: u64 = 32;
const VISITED_BYTES: u64 = 48;

struct Job {
    id: NodeId,
    path: PathBuf,
    depth: u32,
}

struct Queue {
    stack: Vec<Job>,
    /// Jobs on the stack plus jobs being worked on.
    pending: usize,
    /// Worker threads that have not ended.
    alive: usize,
}

/// Data built while the scan runs, behind one lock.
struct Built {
    tree: ScanTree,
    visited: HashSet<(u64, u128)>,
    /// `(identity key, node id)` of files that may be hard links.
    candidates: Vec<(u128, NodeId)>,
    budget: ItemBudget,
    memory: MemoryGuard,
    /// Tree size at the last memory check, so the check runs every few thousand entries.
    last_memory_check: usize,
}

struct Shared<'a> {
    params: &'a ItemParams<'a>,
    env: &'a ItemEnv<'a>,
    root: PathBuf,
    root_volume: Option<u64>,
    built: Mutex<Built>,
    queue: Mutex<Queue>,
    work: Condvar,
    finished: Condvar,
    stop: AtomicU8,
    files: AtomicU64,
    folders: AtomicU64,
    bytes: AtomicU64,
    current: Mutex<PathBuf>,
    disconnected_at: Mutex<Option<SystemTime>>,
}

/// Scans `start` and returns the finished tree.
///
/// Errors only when the start folder itself cannot be listed: [`CoreError::PathNotFound`] or
/// [`CoreError::NotReadable`]. Everything after that ends in a (possibly partial) tree.
pub fn scan_item(
    start: &Path,
    params: &ItemParams<'_>,
    env: &ItemEnv<'_>,
) -> Result<ItemOutcome, CoreError> {
    let began = Instant::now();
    let mut root_raw = Vec::new();
    if let Err(e) = params.reader.list_dir(start, &mut root_raw) {
        return Err(match e.kind() {
            ErrorKind::NotFound => CoreError::PathNotFound(start.to_path_buf()),
            ErrorKind::PermissionDenied => CoreError::NotReadable(start.to_path_buf()),
            _ => CoreError::Io(format!("{}: {e}", start.display())),
        });
    }
    let identity = params.reader.dir_identity(start).and_then(usable_identity);
    let modified = std::fs::metadata(start)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(|t| match t.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        });
    let mut tree = ScanTree::new(
        start.to_path_buf(),
        params.kind,
        params.mode,
        params.whole_drive,
        modified,
        1 << 12,
    );
    tree.set_memory_limit(params.limits.memory_cap.saturating_sub(params.held_bytes));
    let mut visited = HashSet::new();
    if let Some(id) = identity {
        visited.insert((id.volume, id.index));
    }
    let shared = Shared {
        params,
        env,
        root: start.to_path_buf(),
        root_volume: identity.map(|i| i.volume),
        built: Mutex::new(Built {
            tree,
            visited,
            candidates: Vec::new(),
            budget: ItemBudget::new(params.plan.item_limit, params.plan.notice_items),
            memory: MemoryGuard::new(&params.limits),
            last_memory_check: 0,
        }),
        queue: Mutex::new(Queue {
            stack: Vec::new(),
            pending: 0,
            alive: 0,
        }),
        work: Condvar::new(),
        finished: Condvar::new(),
        stop: AtomicU8::new(STOP_NONE),
        files: AtomicU64::new(0),
        folders: AtomicU64::new(1),
        bytes: AtomicU64::new(0),
        current: Mutex::new(start.to_path_buf()),
        disconnected_at: Mutex::new(None),
    };
    shared.integrate(
        Job {
            id: 0,
            path: start.to_path_buf(),
            depth: 0,
        },
        &root_raw,
    );

    let threads = params.plan.threads.max(1);
    lock(&shared.queue).alive = threads;
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| shared.worker());
        }
        shared.coordinate(began);
    });

    if params.kind == ScanKind::Full {
        shared.fix_hard_links(&mut lock(&shared.built), began);
    }
    let built = shared.built.into_inner().unwrap_or_else(|e| e.into_inner());
    let reason = shared.stop.load(Ordering::SeqCst);
    let state = match reason {
        STOP_CANCELLED => ResultState::Partial(PartialReason::Cancelled),
        STOP_LIMIT => ResultState::Partial(PartialReason::NormalModeLimit),
        STOP_MEMORY => ResultState::Partial(PartialReason::MemoryLimit),
        STOP_DISCONNECTED => ResultState::Partial(PartialReason::Disconnected),
        _ => ResultState::Complete,
    };
    let mut tree = built.tree;
    tree.finish(FinishInfo {
        state,
        elapsed: began.elapsed(),
        taken_at: SystemTime::now(),
    });
    tree.shrink();
    let disconnected_at = *lock(&shared.disconnected_at);
    Ok(ItemOutcome {
        tree,
        state,
        disconnected_at,
    })
}

/// Locks a mutex. A panic in another thread does not make the data unusable for the scan.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared<'_> {
    /// Asks every thread to stop. The first reason wins.
    fn request_stop(&self, reason: u8) {
        let _ = self
            .stop
            .compare_exchange(STOP_NONE, reason, Ordering::SeqCst, Ordering::SeqCst);
        // Take the queue lock so a thread that is about to wait does not miss the wake-up.
        let _q = lock(&self.queue);
        self.work.notify_all();
        self.finished.notify_all();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst) != STOP_NONE
    }

    /// Waits for the next folder to read. `None` means the scan is over for this thread.
    fn next_job(&self) -> Option<Job> {
        let mut q = lock(&self.queue);
        loop {
            if self.stopped() {
                return None;
            }
            if let Some(job) = q.stack.pop() {
                return Some(job);
            }
            if q.pending == 0 {
                return None;
            }
            q = self.work.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn job_done(&self) {
        let mut q = lock(&self.queue);
        q.pending -= 1;
        if q.pending == 0 {
            self.work.notify_all();
        }
    }

    fn worker(&self) {
        struct JobDone<'s, 'a>(&'s Shared<'a>);
        impl Drop for JobDone<'_, '_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.request_stop(STOP_CANCELLED);
                }
                self.0.job_done();
            }
        }
        struct Exit<'s, 'a>(&'s Shared<'a>);
        impl Drop for Exit<'_, '_> {
            fn drop(&mut self) {
                let mut q = lock(&self.0.queue);
                q.alive -= 1;
                self.0.finished.notify_all();
                self.0.work.notify_all();
            }
        }
        let _exit = Exit(self);
        let reader = self.params.reader;
        if self.params.plan.background {
            reader.set_background_priority(true);
        }
        let mut raw: Vec<RawEntry> = Vec::new();
        while let Some(job) = self.next_job() {
            // Counts the job as done also when `work_on` panics, so the other threads do not wait
            // for it for ever (Minor 7).
            let _done = JobDone(self);
            self.work_on(job, &mut raw);
        }
        if self.params.plan.background {
            reader.set_background_priority(false);
        }
    }

    /// Lists one folder and adds the listing to the tree.
    fn work_on(&self, job: Job, raw: &mut Vec<RawEntry>) {
        if self.env.control.should_stop(self.env.token) {
            self.request_stop(STOP_CANCELLED);
            return;
        }
        if job.depth >= MAX_DEPTH {
            // The last guard against runaway nesting.
            let _ = lock(&self.built)
                .tree
                .mark_status(job.id, NodeStatus::SkippedLoop);
            return;
        }
        if let Ok(mut c) = self.current.try_lock() {
            c.clone_from(&job.path);
        }
        raw.clear();
        match self.params.reader.list_dir(&job.path, raw) {
            Ok(()) => self.integrate(job, raw),
            Err(e) => self.listing_failed(&job, &e),
        }
    }

    fn listing_failed(&self, job: &Job, e: &std::io::Error) {
        // A folder that cannot be listed for a reason other than "access denied" can mean the
        // whole drive is gone (AC-11.1). Check the start folder before blaming this folder.
        // A start folder deleted by the user is not a disconnected drive: the drive itself must be
        // gone too (Minor 6).
        if e.kind() != ErrorKind::PermissionDenied
            && !self.params.reader.is_available(&self.root)
            && !self
                .params
                .reader
                .is_available(&super::queue::drive_root_of(&self.root))
        {
            *lock(&self.disconnected_at) = Some(SystemTime::now());
            self.request_stop(STOP_DISCONNECTED);
            return;
        }
        match e.kind() {
            // The folder vanished during the scan: ignored (AC-3.3).
            ErrorKind::NotFound => {}
            _ => {
                let _ = lock(&self.built)
                    .tree
                    .mark_status(job.id, NodeStatus::NoAccess);
            }
        }
    }

    /// Turns a listing into tree entries and queues the folders to read next.
    fn integrate(&self, job: Job, raw: &[RawEntry]) {
        let params = self.params;
        let skip_placeholders = params.scope.skips_cloud_placeholders();
        let quick = params.kind == ScanKind::Quick;
        // Entries are built without the lock. `entries[i]` always belongs to `raw[i]`.
        let mut entries: Vec<NewEntry<'_>> = Vec::with_capacity(raw.len());
        for r in raw.iter() {
            entries.push(self.entry_for(&job.path, r, skip_placeholders));
        }

        let mut guard = lock(&self.built);
        let built = &mut *guard;

        // Visited-directory check: a folder reached twice is a loop.
        for (e, r) in entries.iter_mut().zip(raw.iter()) {
            if e.kind == NodeKind::Folder && e.status == NodeStatus::Normal {
                if let Some(id) = r.identity.and_then(usable_identity) {
                    if !built.visited.insert((id.volume, id.index)) {
                        e.status = NodeStatus::SkippedLoop;
                    }
                }
            }
        }

        // Memory rules (2 GB warning, 4 GB stop), checked every few thousand entries.
        if built.tree.len() >= built.last_memory_check + 4096 || built.last_memory_check == 0 {
            built.last_memory_check = built.tree.len().max(1);
            let used = params.held_bytes
                + built.tree.projected_memory_bytes()
                + built.candidates.capacity() as u64 * CANDIDATE_BYTES
                + built.visited.len() as u64 * VISITED_BYTES;
            match built.memory.check(used) {
                MemoryStatus::Ok => {}
                MemoryStatus::Warning(bytes) => {
                    let _ = self.env.events.send(ScanEvent::Notice {
                        index: params.index,
                        notice: ScanNotice::MemoryWarning { bytes },
                    });
                }
                MemoryStatus::Stop => {
                    self.request_stop(STOP_MEMORY);
                    return;
                }
            }
        }

        // Item limit of normal mode: files and folders count, skipped folders and links do not.
        let wanted = entries
            .iter()
            .filter(|e| e.kind != NodeKind::Link && e.status == NodeStatus::Normal)
            .count() as u64;
        let admit = built.budget.admit(wanted);
        if let Some(items) = admit.notice {
            let _ = self.env.events.send(ScanEvent::Notice {
                index: params.index,
                notice: ScanNotice::NearNormalLimit {
                    items,
                    limit: params.limits.item_limit,
                },
            });
        }
        if admit.allowed < wanted {
            let mut counted = 0u64;
            let cut = entries
                .iter()
                .position(|e| {
                    if e.kind != NodeKind::Link && e.status == NodeStatus::Normal {
                        if counted == admit.allowed {
                            return true;
                        }
                        counted += 1;
                    }
                    false
                })
                .unwrap_or(entries.len());
            entries.truncate(cut);
        }

        let first = match built.tree.add_children(job.id, &entries) {
            Ok(range) => range.start,
            Err(CoreError::MemoryLimit) => {
                self.request_stop(STOP_MEMORY);
                return;
            }
            // The folder already has its children or is not a normal folder: nothing to add.
            Err(_) => return,
        };

        let mut next: Vec<(NodeId, usize)> = Vec::new();
        let (mut files, mut folders, mut bytes) = (0u64, 0u64, 0u64);
        for (i, (e, r)) in entries.iter().zip(raw.iter()).enumerate() {
            let id = first + i as NodeId;
            match e.kind {
                NodeKind::File => {
                    files += 1;
                    bytes += e.size;
                    if let Some(identity) = r.identity.and_then(usable_identity).filter(|_| !quick)
                    {
                        built
                            .candidates
                            .push((identity_key(identity.volume, identity.index), id));
                    }
                }
                NodeKind::Folder => {
                    folders += 1;
                    if e.status == NodeStatus::Normal {
                        next.push((id, i));
                    }
                }
                NodeKind::Link => {}
            }
        }
        let jobs: Vec<Job> = next
            .iter()
            .map(|&(id, i)| Job {
                id,
                path: job.path.join(&raw[i].name),
                depth: job.depth + 1,
            })
            .collect();
        drop(entries);
        drop(guard);

        self.files.fetch_add(files, Ordering::Relaxed);
        self.folders.fetch_add(folders, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        if admit.limit_reached {
            self.request_stop(STOP_LIMIT);
            return;
        }
        if !jobs.is_empty() {
            let n = jobs.len();
            let mut q = lock(&self.queue);
            q.pending += n;
            q.stack.extend(jobs);
            if n == 1 {
                self.work.notify_one();
            } else {
                self.work.notify_all();
            }
        }
    }

    /// The tree entry for one raw entry, with scope rules applied. Reads link targets.
    fn entry_for<'r>(
        &self,
        parent: &Path,
        r: &'r RawEntry,
        skip_placeholders: bool,
    ) -> NewEntry<'r> {
        let mut e = match r.kind {
            RawKind::File => {
                // A quick scan does not report allocated size: it shows the logical size.
                let allocated = if self.params.kind == ScanKind::Quick && !r.cloud {
                    r.size
                } else {
                    r.allocated
                };
                let mut e = NewEntry::file(&r.name, r.size, allocated, r.modified);
                e.cloud_placeholder = r.cloud;
                e
            }
            RawKind::Link => {
                let target = self.params.reader.link_target(&parent.join(&r.name));
                NewEntry::link(&r.name, target, r.modified)
            }
            RawKind::Folder => {
                let crossing = match (self.root_volume, r.identity) {
                    (Some(root), Some(id)) => id.volume != root,
                    _ => false,
                };
                if crossing {
                    // Another file system mounted inside the scan: listed, not entered.
                    NewEntry::link(&r.name, None, r.modified)
                } else if r.cloud && skip_placeholders {
                    NewEntry::skipped_folder(&r.name, NodeStatus::SkippedCloud, r.modified)
                } else {
                    match self.params.scope.classify_folder(parent, &r.name) {
                        ScopeDecision::Scan => NewEntry::folder(&r.name, r.modified),
                        ScopeDecision::Protected => NewEntry::skipped_folder(
                            &r.name,
                            NodeStatus::SkippedProtected,
                            r.modified,
                        ),
                        ScopeDecision::Cloud => {
                            NewEntry::skipped_folder(&r.name, NodeStatus::SkippedCloud, r.modified)
                        }
                    }
                }
            }
        };
        e.cloud_placeholder = e.cloud_placeholder && e.kind == NodeKind::File;
        e
    }

    /// The calling thread's loop: sends progress, watches the cancel buttons and waits until all
    /// workers have ended.
    fn coordinate(&self, began: Instant) {
        let mut last_sent: Option<Instant> = None;
        loop {
            if self.env.control.should_stop(self.env.token) {
                self.request_stop(STOP_CANCELLED);
            }
            let due = last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
            if due {
                self.send_progress(began);
                last_sent = Some(Instant::now());
            }
            let wait = PROGRESS_INTERVAL
                .saturating_sub(last_sent.map_or(Duration::ZERO, |t| t.elapsed()))
                .max(Duration::from_millis(1));
            let q = lock(&self.queue);
            if q.alive == 0 {
                return;
            }
            let (q, _) = self
                .finished
                .wait_timeout(q, wait)
                .unwrap_or_else(|e| e.into_inner());
            if q.alive == 0 {
                return;
            }
        }
    }

    fn send_progress(&self, began: Instant) {
        let current = lock(&self.current).clone();
        let _ = self.env.events.send(ScanEvent::Progress(ScanProgress {
            item_index: self.params.index,
            item_total: self.params.total,
            files: self.files.load(Ordering::Relaxed),
            folders: self.folders.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            current_folder: current,
            elapsed: began.elapsed(),
        }));
    }
}

/// One number for a file identity: the device in the upper half, the file id in the lower half.
/// File ids on Windows use up to 128 bits and the volume is always 0 there; on Unix the inode is
/// 64 bits, so nothing collides.
fn identity_key(volume: u64, index: u128) -> u128 {
    index ^ (u128::from(volume) << 64)
}

/// A file id that tells files apart. A file system or server that reports 0 or all ones for
/// every entry has no identity to offer: using it would merge distinct files as hard links and
/// distinct folders as loops (I1). Such an entry is treated as having no identity.
fn usable_identity(id: crate::platform::FileIdentity) -> Option<crate::platform::FileIdentity> {
    let bad = id.index == 0 || id.index == u128::MAX || id.index == u128::from(u64::MAX);
    (!bad).then_some(id)
}

impl Shared<'_> {
    /// Counts every hard-linked file once (AC-3.2). The name with the smallest full path keeps
    /// the size, read from the file itself; the other names get 0. The choice depends only on
    /// the names, never on thread timing, so two scans of an unchanged tree give the same
    /// result and compare shows no false changes (I2).
    ///
    /// The step checks the stop flag for every group and sends progress. Once the scan is
    /// stopped (cancel, disconnected drive) no file is opened any more: the other names are
    /// still set to 0 from the listing, which touches memory only (I3).
    fn fix_hard_links(&self, built: &mut Built, began: Instant) {
        let mut c = std::mem::take(&mut built.candidates);
        c.sort_unstable();
        let mut last_sent = Instant::now();
        let mut start = 0;
        while start < c.len() {
            let mut end = start + 1;
            while end < c.len() && c[end].0 == c[start].0 {
                end += 1;
            }
            if end - start > 1 {
                if !self.stopped() && self.env.control.should_stop(self.env.token) {
                    self.request_stop(STOP_CANCELLED);
                }
                let mut group: Vec<(String, NodeId)> = c[start..end]
                    .iter()
                    .map(|&(_, id)| (built.tree.full_path(id).unwrap_or_default(), id))
                    .collect();
                group.sort_unstable();
                let keeper = group[0].1;
                // The listing can show an old size for another name, so ask the file itself.
                if !self.stopped() {
                    if let Some((size, allocated)) =
                        self.params.reader.file_sizes(Path::new(&group[0].0))
                    {
                        let _ = built.tree.set_file_sizes(keeper, size, allocated);
                    }
                }
                for &(_, id) in &group[1..] {
                    let _ = built.tree.set_file_sizes(id, 0, 0);
                }
                if last_sent.elapsed() >= PROGRESS_INTERVAL {
                    self.send_progress(began);
                    last_sent = Instant::now();
                }
            }
            start = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{DriveKind, ScanOptions};
    use crate::core::modes;
    use crate::platform::FileIdentity;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::sync::mpsc::channel;

    /// A file system in memory, so loops, stale sizes, failures and disconnects can be set up
    /// exactly.
    #[derive(Default)]
    struct Mock {
        dirs: HashMap<PathBuf, Vec<RawEntry>>,
        denied: HashSet<PathBuf>,
        broken: HashSet<PathBuf>,
        sizes: HashMap<PathBuf, (u64, u64)>,
        targets: HashMap<PathBuf, PathBuf>,
        gone: AtomicBool,
        listed: AtomicUsize,
        /// After this many listings the drive "disappears".
        vanish_after: Option<usize>,
        delay: Option<Duration>,
        /// Number of calls to `file_sizes`, and something to run on each call.
        size_calls: AtomicUsize,
        /// Paths that report "not available" while the drive itself is fine.
        unavailable: HashSet<PathBuf>,
        /// Listing this folder panics.
        panic_in: Option<PathBuf>,
        on_sizes: Option<Box<dyn Fn() + Send + Sync>>,
        /// Something to run on each listing, with its number (0 is the start folder).
        on_list: Option<Box<dyn Fn(usize) + Send + Sync>>,
    }

    impl DirReader for Mock {
        fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> io::Result<()> {
            if let Some(d) = self.delay {
                std::thread::sleep(d);
            }
            if self.panic_in.as_deref() == Some(path) {
                panic!("test: listing panics");
            }
            let n = self.listed.fetch_add(1, Ordering::SeqCst);
            if let Some(f) = &self.on_list {
                f(n);
            }
            if self.vanish_after.is_some_and(|v| n >= v) {
                self.gone.store(true, Ordering::SeqCst);
            }
            if self.gone.load(Ordering::SeqCst) {
                return Err(io::Error::other("device not ready"));
            }
            if self.denied.contains(path) {
                return Err(io::Error::from(ErrorKind::PermissionDenied));
            }
            if self.broken.contains(path) {
                return Err(io::Error::other("strange failure"));
            }
            match self.dirs.get(path) {
                Some(v) => {
                    out.extend(v.iter().cloned());
                    Ok(())
                }
                None => Err(io::Error::from(ErrorKind::NotFound)),
            }
        }
        fn dir_identity(&self, _path: &Path) -> Option<FileIdentity> {
            Some(ident(1))
        }
        fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
            self.size_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(f) = &self.on_sizes {
                f();
            }
            self.sizes.get(path).copied()
        }
        fn link_target(&self, path: &Path) -> Option<PathBuf> {
            self.targets.get(path).cloned()
        }
        fn is_available(&self, path: &Path) -> bool {
            !self.gone.load(Ordering::SeqCst) && !self.unavailable.contains(path)
        }
    }

    fn ident(n: u128) -> FileIdentity {
        FileIdentity {
            volume: 0,
            index: n,
        }
    }

    fn raw(name: &str, kind: RawKind, size: u64, identity: Option<FileIdentity>) -> RawEntry {
        RawEntry {
            name: OsString::from(name),
            kind,
            size,
            allocated: size.div_ceil(4096) * 4096,
            modified: Some(1_000),
            identity,
            cloud: false,
        }
    }
    fn file(name: &str, size: u64) -> RawEntry {
        raw(name, RawKind::File, size, None)
    }
    fn dir(name: &str, id: u128) -> RawEntry {
        raw(name, RawKind::Folder, 0, Some(ident(id)))
    }

    fn base() -> PathBuf {
        std::env::temp_dir().join("scan-full-mock")
    }

    struct Run {
        outcome: ItemOutcome,
        events: Vec<ScanEvent>,
    }

    fn run_with(
        reader: &dyn DirReader,
        start: &Path,
        options: &ScanOptions,
        limits: Limits,
        threads: usize,
        control: &ScanControl,
    ) -> Run {
        run_held(reader, start, options, limits, threads, control, 0)
    }

    fn run_held(
        reader: &dyn DirReader,
        start: &Path,
        options: &ScanOptions,
        limits: Limits,
        threads: usize,
        control: &ScanControl,
        held_bytes: u64,
    ) -> Run {
        let (tx, rx) = channel();
        let mut plan = modes::plan(options.mode, options.kind, DriveKind::Ssd, 8, &limits);
        plan.threads = threads;
        plan.background = false;
        let params = ItemParams {
            reader,
            scope: ScopeRules::new(start, options, &[], true),
            plan,
            limits,
            kind: options.kind,
            mode: options.mode,
            whole_drive: false,
            held_bytes,
            index: 0,
            total: 1,
        };
        let env = ItemEnv {
            control,
            token: control.item_token(),
            events: &tx,
        };
        let outcome = scan_item(start, &params, &env).expect("scan");
        drop(tx);
        Run {
            outcome,
            events: rx.try_iter().collect(),
        }
    }

    fn run(reader: &dyn DirReader, start: &Path, options: &ScanOptions) -> Run {
        run_with(
            reader,
            start,
            options,
            Limits::default(),
            3,
            &ScanControl::new(),
        )
    }

    fn full_perf() -> ScanOptions {
        ScanOptions::new(ScanKind::Full, ScanMode::Performance)
    }

    fn find(t: &ScanTree, name: &str) -> NodeId {
        (0..t.len() as NodeId)
            .find(|&i| t.name(i) == Some(name))
            .unwrap_or_else(|| panic!("no node {name}"))
    }

    #[test]
    fn totals_counts_and_modified_dates() {
        let b = base();
        let mut m = Mock::default();
        m.dirs
            .insert(b.clone(), vec![file("a.txt", 100), dir("sub", 2)]);
        m.dirs
            .insert(b.join("sub"), vec![file("b.txt", 5000), dir("deep", 3)]);
        m.dirs.insert(b.join("sub").join("deep"), vec![]);
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        assert_eq!(r.outcome.state, ResultState::Complete);
        let s = t.summary();
        assert_eq!(s.total_size, 5100);
        assert_eq!(s.total_allocated, 4096 + 8192);
        assert_eq!((s.file_count, s.folder_count), (2, 3));
        assert_eq!(t.item_count(0), Some(4));
        assert_eq!(t.modified(find(t, "a.txt")), Some(1_000));
        assert_eq!(t.size(find(t, "sub")), Some(5000));
    }

    #[test]
    fn hard_link_counts_once_and_uses_the_size_read_from_the_file() {
        // AC-3.2. The listing shows the old size 16384 for both names; the file itself is
        // 21384 bytes (the case found in B2).
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(
            b.clone(),
            vec![
                raw("original.dat", RawKind::File, 16_384, Some(ident(77))),
                raw("linked.dat", RawKind::File, 16_384, Some(ident(77))),
                raw("other.dat", RawKind::File, 10, Some(ident(78))),
            ],
        );
        m.sizes.insert(b.join("original.dat"), (21_384, 24_576));
        m.sizes.insert(b.join("linked.dat"), (21_384, 24_576));
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        assert_eq!(t.summary().total_size, 21_384 + 10);
        assert_eq!(t.summary().total_allocated, 24_576 + 4096);
        let sizes: Vec<u64> = [find(t, "original.dat"), find(t, "linked.dat")]
            .iter()
            .map(|&i| t.size(i).unwrap())
            .collect();
        assert_eq!(sizes.iter().filter(|&&s| s == 0).count(), 1);
        assert_eq!(sizes.iter().sum::<u64>(), 21_384);
    }

    #[test]
    fn a_folder_reached_twice_is_a_loop_and_is_not_entered() {
        // The root has identity 1. `a/back` claims identity 1 again: a loop.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![dir("a", 2)]);
        m.dirs
            .insert(b.join("a"), vec![dir("back", 1), file("x", 1)]);
        // If the loop were followed this would be listed, and the test would see its file.
        m.dirs
            .insert(b.join("a").join("back"), vec![file("never", 9)]);
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        let back = find(t, "back");
        assert_eq!(t.status(back), Some(NodeStatus::SkippedLoop));
        assert_eq!(t.children(back).len(), 0);
        assert!(t.name(find(t, "x")).is_some());
        assert!((0..t.len() as NodeId).all(|i| t.name(i) != Some("never")));
        assert_eq!(r.outcome.state, ResultState::Complete);
    }

    #[test]
    fn two_names_for_one_folder_second_is_skipped() {
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![dir("one", 5), dir("two", 5)]);
        m.dirs.insert(b.join("one"), vec![file("f", 10)]);
        m.dirs.insert(b.join("two"), vec![file("f", 10)]);
        let r = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            1,
            &ScanControl::new(),
        );
        let t = &r.outcome.tree;
        let skipped = (0..t.len() as NodeId)
            .filter(|&i| t.status(i) == Some(NodeStatus::SkippedLoop))
            .count();
        assert_eq!(skipped, 1);
        assert_eq!(t.summary().total_size, 10, "counted once");
    }

    #[test]
    fn links_are_listed_with_their_target_and_not_followed() {
        // AC-5.6.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(
            b.clone(),
            vec![raw("lnk", RawKind::Link, 0, None), file("f", 7)],
        );
        m.targets.insert(b.join("lnk"), PathBuf::from("elsewhere"));
        m.dirs
            .insert(b.join("lnk"), vec![file("inside", 1_000_000)]);
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        let l = find(t, "lnk");
        assert_eq!(t.kind(l), Some(NodeKind::Link));
        assert_eq!(t.link_target(l), Some(Path::new("elsewhere")));
        assert_eq!(t.summary().total_size, 7);
    }

    #[test]
    fn unreadable_folder_is_no_access_and_the_rest_is_scanned() {
        // AC-2.3 wording for the full scan: listed as "no access".
        let b = base();
        let mut m = Mock::default();
        m.dirs
            .insert(b.clone(), vec![dir("locked", 2), dir("ok", 3)]);
        m.denied.insert(b.join("locked"));
        m.broken.insert(b.join("ok"));
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        assert_eq!(t.status(find(t, "locked")), Some(NodeStatus::NoAccess));
        // A strange failure while the drive is still there is also "no access".
        assert_eq!(t.status(find(t, "ok")), Some(NodeStatus::NoAccess));
        assert_eq!(r.outcome.state, ResultState::Complete);
    }

    #[test]
    fn a_folder_that_vanishes_during_the_scan_is_ignored() {
        // AC-3.3: no entry for it in the mock, so listing it says "not found".
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![dir("gone", 2), file("f", 3)]);
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        assert_eq!(t.status(find(t, "gone")), Some(NodeStatus::Normal));
        assert_eq!(r.outcome.state, ResultState::Complete);
        assert_eq!(t.summary().total_size, 3);
    }

    #[test]
    fn protected_and_cloud_folders_are_listed_and_not_read() {
        // AC-5.1, AC-5.2, AC-5.5.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(
            b.clone(),
            vec![
                dir("Windows", 2),
                dir("OneDrive", 3),
                dir("Users", 4),
                dir("$Recycle.Bin", 5),
            ],
        );
        for d in ["Windows", "OneDrive", "Users", "$Recycle.Bin"] {
            m.dirs.insert(b.join(d), vec![file("f", 1000)]);
        }
        let mut o = full_perf();
        o.system_root = Some(b.join("Windows"));
        o.cloud_roots = vec![b.join("OneDrive")];
        let control = ScanControl::new();
        // The recycle bin comes from the extra protected list, so build the scope by hand.
        let (tx, _rx) = channel();
        let limits = Limits::default();
        let mut plan = modes::plan(o.mode, o.kind, DriveKind::Ssd, 8, &limits);
        plan.threads = 2;
        let params = ItemParams {
            reader: &m,
            scope: ScopeRules::new(&b, &o, &[b.join("$Recycle.Bin")], true),
            plan,
            limits,
            kind: o.kind,
            mode: o.mode,
            whole_drive: false,
            held_bytes: 0,
            index: 0,
            total: 1,
        };
        let env = ItemEnv {
            control: &control,
            token: control.item_token(),
            events: &tx,
        };
        let out = scan_item(&b, &params, &env).unwrap();
        let t = &out.tree;
        assert_eq!(
            t.status(find(t, "Windows")),
            Some(NodeStatus::SkippedProtected)
        );
        assert_eq!(
            t.status(find(t, "$Recycle.Bin")),
            Some(NodeStatus::SkippedProtected)
        );
        assert_eq!(
            t.status(find(t, "OneDrive")),
            Some(NodeStatus::SkippedCloud)
        );
        assert_eq!(t.status(find(t, "Users")), Some(NodeStatus::Normal));
        assert_eq!(t.summary().total_size, 1000, "only Users is counted");

        // Included cloud folders are read.
        let mut o2 = o.clone();
        o2.include_cloud = true;
        let params2 = ItemParams {
            scope: ScopeRules::new(&b, &o2, &[b.join("$Recycle.Bin")], true),
            plan,
            ..params
        };
        let out = scan_item(&b, &params2, &env).unwrap();
        assert_eq!(out.tree.summary().total_size, 2000);
        assert_eq!(
            out.tree.status(find(&out.tree, "OneDrive")),
            Some(NodeStatus::Normal)
        );
    }

    #[test]
    fn cloud_placeholders_count_zero_on_disk_and_are_flagged() {
        // AC-5.5.
        let b = base();
        let mut m = Mock::default();
        let mut cloud = file("online.docx", 5000);
        cloud.cloud = true;
        m.dirs.insert(b.clone(), vec![cloud, file("local.txt", 10)]);
        let r = run(&m, &b, &full_perf());
        let t = &r.outcome.tree;
        let c = find(t, "online.docx");
        assert_eq!(t.is_cloud_placeholder(c), Some(true));
        assert_eq!(t.allocated(c), Some(0));
        assert_eq!(t.size(c), Some(5000));
        assert_eq!(t.summary().total_allocated, 4096);
    }

    #[test]
    fn nesting_deeper_than_the_cap_is_cut_off() {
        let b = base();
        let mut m = Mock::default();
        let mut path = b.clone();
        let depth = MAX_DEPTH as usize + 5;
        m.dirs.insert(path.clone(), vec![dir("d", 100)]);
        for i in 0..depth {
            path = path.join("d");
            let next = vec![dir("d", 101 + i as u128), file("f", 1)];
            m.dirs.insert(path.clone(), next);
        }
        let r = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            2,
            &ScanControl::new(),
        );
        let t = &r.outcome.tree;
        let cut = (0..t.len() as NodeId)
            .filter(|&i| t.status(i) == Some(NodeStatus::SkippedLoop))
            .count();
        assert_eq!(cut, 1);
        assert!(t.len() < 2 * MAX_DEPTH as usize + 10);
        assert_eq!(r.outcome.state, ResultState::Complete);
    }

    fn many_files(n: usize) -> Vec<RawEntry> {
        (0..n).map(|i| file(&format!("f{i}"), 1)).collect()
    }

    fn limited(items: u64, notice: u64) -> Limits {
        Limits {
            item_limit: items,
            notice_items: notice,
            ..Limits::default()
        }
    }

    #[test]
    fn normal_mode_stops_at_the_item_limit_and_marks_partial() {
        // AC-4.3a with small numbers: limit 10, notice at 5.
        let b = base();
        let mut m = Mock::default();
        m.dirs
            .insert(b.clone(), vec![dir("a", 2), dir("b", 3), dir("c", 4)]);
        for d in ["a", "b", "c"] {
            m.dirs.insert(b.join(d), many_files(6));
        }
        let o = ScanOptions::new(ScanKind::Full, ScanMode::Normal);
        let r = run_with(&m, &b, &o, limited(10, 5), 1, &ScanControl::new());
        let t = &r.outcome.tree;
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::NormalModeLimit)
        );
        let s = t.summary();
        // Root has 3 folders (3 items), so 7 more files fit: exactly 10 items in total.
        assert_eq!(s.file_count + s.folder_count - 1, 10);
        let notices: Vec<_> = r
            .events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Notice { notice, .. } => Some(notice.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 1);
        assert!(matches!(
            notices[0],
            ScanNotice::NearNormalLimit { limit: 10, .. }
        ));
    }

    #[test]
    fn performance_mode_has_no_item_limit() {
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), many_files(50));
        let r = run_with(&m, &b, &full_perf(), limited(10, 5), 2, &ScanControl::new());
        assert_eq!(r.outcome.state, ResultState::Complete);
        assert_eq!(r.outcome.tree.summary().file_count, 50);
        assert!(r
            .events
            .iter()
            .all(|e| !matches!(e, ScanEvent::Notice { .. })));
    }

    #[test]
    fn exactly_the_limit_is_still_complete() {
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), many_files(10));
        let o = ScanOptions::new(ScanKind::Full, ScanMode::Normal);
        let r = run_with(&m, &b, &o, limited(10, 100), 1, &ScanControl::new());
        assert_eq!(r.outcome.state, ResultState::Complete);
    }

    #[test]
    fn skipped_folders_and_links_do_not_count_toward_the_limit() {
        let b = base();
        let mut m = Mock::default();
        let mut entries: Vec<RawEntry> = (0..20)
            .map(|i| raw(&format!("l{i}"), RawKind::Link, 0, None))
            .collect();
        entries.extend(many_files(5));
        m.dirs.insert(b.clone(), entries);
        let o = ScanOptions::new(ScanKind::Full, ScanMode::Normal);
        let r = run_with(&m, &b, &o, limited(5, 100), 1, &ScanControl::new());
        assert_eq!(r.outcome.state, ResultState::Complete);
        assert_eq!(r.outcome.tree.summary().file_count, 5);
    }

    #[test]
    fn memory_cap_stops_cleanly_and_warning_is_sent_once() {
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![dir("a", 2), dir("b", 3)]);
        m.dirs.insert(b.join("a"), many_files(5));
        m.dirs.insert(b.join("b"), many_files(5));

        let tiny = Limits {
            memory_warning: 1,
            memory_cap: 1,
            ..Limits::default()
        };
        let r = run_with(&m, &b, &full_perf(), tiny, 2, &ScanControl::new());
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::MemoryLimit)
        );
        assert!(r.outcome.tree.is_finished());

        let warn_only = Limits {
            memory_warning: 1,
            ..Limits::default()
        };
        let r = run_with(&m, &b, &full_perf(), warn_only, 2, &ScanControl::new());
        assert_eq!(r.outcome.state, ResultState::Complete);
        let warnings = r
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    ScanEvent::Notice {
                        notice: ScanNotice::MemoryWarning { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(warnings, 1);
    }

    #[test]
    fn cancel_keeps_the_partial_tree() {
        // AC-3.5.
        let b = base();
        let mut m = Mock::default();
        let mut root = Vec::new();
        for i in 0..40 {
            root.push(dir(&format!("d{i}"), 10 + i as u128));
            m.dirs.insert(b.join(format!("d{i}")), many_files(3));
        }
        m.dirs.insert(b.clone(), root);
        // "Cancel" arrives while the fifth subfolder is being listed, not after some time.
        let control = std::sync::Arc::new(ScanControl::new());
        let c2 = std::sync::Arc::clone(&control);
        m.on_list = Some(Box::new(move |n| {
            if n == 5 {
                c2.cancel_this();
            }
        }));
        let r = run_with(&m, &b, &full_perf(), Limits::default(), 1, &control);
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::Cancelled)
        );
        let t = &r.outcome.tree;
        assert!(t.is_finished());
        assert_eq!(t.summary().file_count, 15, "what was found is kept");
        assert_eq!(m.listed.load(Ordering::SeqCst), 6, "the scan stopped there");
    }

    #[test]
    fn a_vanishing_drive_ends_the_item_as_disconnected() {
        // AC-11.1.
        let b = base();
        let mut m = Mock {
            vanish_after: Some(3),
            ..Mock::default()
        };
        let mut root = Vec::new();
        for i in 0..10 {
            root.push(dir(&format!("d{i}"), 10 + i as u128));
            m.dirs.insert(b.join(format!("d{i}")), many_files(2));
        }
        m.dirs.insert(b.clone(), root);
        let r = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            1,
            &ScanControl::new(),
        );
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::Disconnected)
        );
        assert!(r.outcome.disconnected_at.is_some());
        assert!(r.outcome.tree.is_finished());
    }

    #[test]
    fn progress_is_sent_at_most_every_100_ms() {
        // AC-3.4: counters and the current folder, rate limited.
        let b = base();
        let mut m = Mock {
            delay: Some(Duration::from_millis(5)),
            ..Mock::default()
        };
        let mut root = Vec::new();
        for i in 0..60 {
            root.push(dir(&format!("d{i}"), 10 + i as u128));
            m.dirs.insert(b.join(format!("d{i}")), many_files(2));
        }
        m.dirs.insert(b.clone(), root);
        let began = Instant::now();
        let r = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            1,
            &ScanControl::new(),
        );
        let elapsed = began.elapsed();
        let progress: Vec<&ScanProgress> = r
            .events
            .iter()
            .filter_map(|e| match e {
                ScanEvent::Progress(p) => Some(p),
                _ => None,
            })
            .collect();
        assert!(!progress.is_empty());
        let max = elapsed.as_millis() / 100 + 1;
        assert!(
            progress.len() as u128 <= max,
            "{} events in {:?}",
            progress.len(),
            elapsed
        );
        for w in progress.windows(2) {
            assert!(w[1].elapsed - w[0].elapsed >= Duration::from_millis(90));
            assert!(w[1].files >= w[0].files);
        }
    }

    #[test]
    fn root_that_cannot_be_listed_is_an_error() {
        let b = base();
        let mut m = Mock::default();
        m.denied.insert(b.clone());
        let (tx, _rx) = channel();
        let control = ScanControl::new();
        let o = full_perf();
        let limits = Limits::default();
        let params = ItemParams {
            reader: &m,
            scope: ScopeRules::new(&b, &o, &[], true),
            plan: modes::plan(o.mode, o.kind, DriveKind::Ssd, 4, &limits),
            limits,
            kind: o.kind,
            mode: o.mode,
            whole_drive: false,
            held_bytes: 0,
            index: 0,
            total: 1,
        };
        let env = ItemEnv {
            control: &control,
            token: control.item_token(),
            events: &tx,
        };
        assert!(matches!(
            scan_item(&b, &params, &env),
            Err(CoreError::NotReadable(_))
        ));
        let m2 = Mock::default();
        let params2 = ItemParams {
            reader: &m2,
            ..params
        };
        assert!(matches!(
            scan_item(&b, &params2, &env),
            Err(CoreError::PathNotFound(_))
        ));
    }

    #[test]
    fn many_threads_give_the_same_answer_as_one() {
        let b = base();
        let mut m = Mock::default();
        let mut root = Vec::new();
        for i in 0..30 {
            root.push(dir(&format!("d{i}"), 10 + i as u128));
            let mut sub = many_files(7);
            sub.push(dir("inner", 1000 + i as u128));
            m.dirs.insert(b.join(format!("d{i}")), sub);
            m.dirs
                .insert(b.join(format!("d{i}")).join("inner"), many_files(3));
        }
        m.dirs.insert(b.clone(), root);
        let one = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            1,
            &ScanControl::new(),
        );
        let many = run_with(
            &m,
            &b,
            &full_perf(),
            Limits::default(),
            8,
            &ScanControl::new(),
        );
        let (a, c) = (one.outcome.tree.summary(), many.outcome.tree.summary());
        assert_eq!(
            (a.total_size, a.file_count, a.folder_count),
            (c.total_size, c.file_count, c.folder_count)
        );
        assert_eq!(a.file_count, 300);
    }

    #[test]
    fn the_hard_link_size_goes_to_the_smallest_path_on_every_scan() {
        // I2: the size of a file with names in two folders must not move between scans, or
        // compare reports changes where nothing changed. Many folders and threads, many runs.
        let b = base();
        let mut m = Mock::default();
        let names: Vec<String> = (0..24).map(|i| format!("d{i:02}")).collect();
        m.dirs.insert(
            b.clone(),
            names
                .iter()
                .enumerate()
                .map(|(i, n)| dir(n, 100 + i as u128))
                .collect(),
        );
        for n in &names {
            m.dirs.insert(
                b.join(n),
                vec![raw("shared.bin", RawKind::File, 5000, Some(ident(9_999)))],
            );
        }
        for n in &names {
            m.sizes.insert(b.join(n).join("shared.bin"), (5000, 8192));
        }
        for run_no in 0..40 {
            let r = run_with(
                &m,
                &b,
                &full_perf(),
                Limits::default(),
                4,
                &ScanControl::new(),
            );
            let t = &r.outcome.tree;
            assert_eq!(t.summary().total_size, 5000, "run {run_no}");
            let d00 = find(t, "d00");
            assert_eq!(t.size(d00), Some(5000), "run {run_no}: d00 holds the size");
            for n in &names[1..] {
                assert_eq!(t.size(find(t, n)), Some(0), "run {run_no}: {n}");
            }
        }
    }

    #[test]
    fn ids_that_are_all_zero_or_all_ones_do_not_merge_files_or_folders() {
        // I1: a file system that gives no real ids must not turn distinct files into one hard
        // link, or distinct folders into a loop.
        for bad in [0u128, u128::MAX, u128::from(u64::MAX)] {
            let b = base();
            let mut m = Mock::default();
            m.dirs.insert(
                b.clone(),
                vec![
                    dir("one", bad),
                    dir("two", bad),
                    raw("a.bin", RawKind::File, 500, Some(ident(bad))),
                    raw("b.bin", RawKind::File, 500, Some(ident(bad))),
                ],
            );
            m.dirs.insert(
                b.join("one"),
                vec![raw("c.bin", RawKind::File, 500, Some(ident(bad)))],
            );
            m.dirs.insert(
                b.join("two"),
                vec![raw("d.bin", RawKind::File, 500, Some(ident(bad)))],
            );
            let r = run(&m, &b, &full_perf());
            let t = &r.outcome.tree;
            assert_eq!(t.summary().total_size, 2000, "id {bad:#x}");
            assert_eq!(t.status(find(t, "one")), Some(NodeStatus::Normal));
            assert_eq!(t.status(find(t, "two")), Some(NodeStatus::Normal));
            assert_eq!(r.outcome.state, ResultState::Complete);
        }
    }

    #[test]
    fn cancel_stops_the_hard_link_step() {
        // I3: many hard-link groups; the user cancels while they are read. No further file is
        // opened after the cancel, and the result is partial (cancelled).
        let b = base();
        let mut m = Mock::default();
        let mut entries = Vec::new();
        for i in 0..60u128 {
            entries.push(raw(
                &format!("a{i:02}"),
                RawKind::File,
                100,
                Some(ident(1000 + i)),
            ));
            entries.push(raw(
                &format!("b{i:02}"),
                RawKind::File,
                100,
                Some(ident(1000 + i)),
            ));
        }
        m.dirs.insert(b.clone(), entries);
        let control = std::sync::Arc::new(ScanControl::new());
        let c2 = std::sync::Arc::clone(&control);
        m.on_sizes = Some(Box::new(move || c2.cancel_all()));
        let r = run_with(&m, &b, &full_perf(), Limits::default(), 2, &control);
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::Cancelled)
        );
        assert_eq!(
            m.size_calls.load(Ordering::SeqCst),
            1,
            "no file is opened after the cancel"
        );
        // The other names are still set to 0 from memory: nothing is counted twice.
        assert_eq!(r.outcome.tree.summary().total_size, 60 * 100);
    }

    #[test]
    fn a_disconnected_drive_does_not_open_files_in_the_hard_link_step() {
        // I3: after a disconnect the files are on a dead drive; no open goes there.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(
            b.clone(),
            vec![
                raw("x1", RawKind::File, 100, Some(ident(5))),
                raw("x2", RawKind::File, 100, Some(ident(5))),
                dir("sub", 6),
            ],
        );
        // Listing `sub` fails and the start folder is then unreachable: a disconnect.
        m.broken.insert(b.join("sub"));
        m.dirs.insert(b.join("sub"), vec![]);
        m.vanish_after = Some(1);
        let r = run(&m, &b, &full_perf());
        assert_eq!(
            r.outcome.state,
            ResultState::Partial(PartialReason::Disconnected)
        );
        assert_eq!(m.size_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn memory_held_by_other_results_counts_against_the_cap() {
        // I4: the cap covers the queue. A scan that starts with the cap already used by live
        // results stops cleanly at once; with room left it completes.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![file("a", 1), file("b", 2)]);
        let limits = Limits {
            memory_cap: 1_000_000,
            memory_warning: 900_000,
            ..Limits::default()
        };
        let control = ScanControl::new();
        let free = run_held(&m, &b, &full_perf(), limits, 1, &control, 0);
        assert_eq!(free.outcome.state, ResultState::Complete);
        let full = run_held(
            &m,
            &b,
            &full_perf(),
            limits,
            1,
            &ScanControl::new(),
            1_000_000,
        );
        assert_eq!(
            full.outcome.state,
            ResultState::Partial(PartialReason::MemoryLimit)
        );
    }

    #[test]
    fn a_deleted_start_folder_is_not_reported_as_a_disconnected_drive() {
        // Minor 6: the start folder is gone but its drive is fine.
        let b = base();
        let mut m = Mock::default();
        m.dirs.insert(b.clone(), vec![dir("sub", 5)]);
        m.broken.insert(b.join("sub"));
        m.unavailable.insert(b.clone());
        let r = run(&m, &b, &full_perf());
        assert_ne!(
            r.outcome.state,
            ResultState::Partial(PartialReason::Disconnected)
        );
        assert!(r.outcome.disconnected_at.is_none());
    }

    #[test]
    fn a_panicking_worker_does_not_leave_the_others_waiting() {
        // Minor 7: the job of the panicking thread counts as done, so the scan ends (with the
        // panic) instead of waiting for the user to cancel.
        let b = base();
        let mut m = Mock::default();
        m.dirs
            .insert(b.clone(), vec![dir("boom", 5), dir("fine", 6)]);
        m.dirs.insert(b.join("fine"), vec![file("f", 1)]);
        m.panic_in = Some(b.join("boom"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_with(
                    &m,
                    &b,
                    &full_perf(),
                    Limits::default(),
                    3,
                    &ScanControl::new(),
                );
            }));
            let _ = tx.send(result.is_err());
        });
        let ended = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the scan must end, not wait for ever");
        assert!(ended, "the panic reaches the caller");
    }
}
