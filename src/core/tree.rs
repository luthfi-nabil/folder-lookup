//! Tree storage for one scan result (task B3).
//!
//! One arena of parallel vectors, integer ids, names in one shared string:
//!
//! * `NodeId` 0 is the root. A parent always has a smaller id than its children, so totals
//!   are computed in one backwards pass ([`ScanTree::finish`]).
//! * The children of a folder are stored next to each other. A folder gets all its children
//!   in one call to [`ScanTree::add_children`] (a scanner lists a directory in one go anyway).
//! * Hard links count once: the scanner passes size 0 for the second and later names of one
//!   file. The tree adds up what it is given.
//! * Skipped items (protected, cloud, loop, no access) and links are entries of size 0 with a
//!   [`NodeStatus`] or [`NodeKind::Link`]. A cloud placeholder keeps its logical size but has
//!   allocated size 0 and a flag (AC-5.5).
//! * `item_count` of a folder is the number of entries below it (files, folders and links).
//! * [`ScanTree::memory_bytes`] counts what the arena holds, and [`ScanTree::projected_memory_bytes`] adds the index, for the 2 GB warning and the
//!   4 GB stop. [`ScanTree::add_children`] refuses to grow past the limit set with
//!   [`ScanTree::set_memory_limit`] and returns [`CoreError::MemoryLimit`] (the scanner then
//!   finishes the result as `Partial(MemoryLimit)`).
//!
//! The query side (`ResultsSource::query` and `rows`) is task B9; it reads the accessors here.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::contract::{
    CoreError, Crumb, NodeId, NodeInfo, NodeKind, NodeStatus, PartialReason, ResultState,
    ResultSummary, ScanKind, ScanMode, MEMORY_HARD_CAP_BYTES, MEMORY_WARNING_BYTES,
};
use super::query::{QueryData, INDEX_BYTES_PER_ENTRY};

/// Bytes used per node by the parallel vectors (not counting names and link targets).
const BYTES_PER_NODE: u64 = 4 + 4 + 4 + 1 + 1 + 1 + 8 + 8 + 4 + 8 + 4;

/// One entry handed to [`ScanTree::add_children`].
#[derive(Debug, Clone)]
pub struct NewEntry<'a> {
    /// The name as the file system gives it. Kept in full, never shortened (AC-6.4).
    /// Names that are not valid text are stored lossily.
    pub name: &'a OsStr,
    pub kind: NodeKind,
    pub status: NodeStatus,
    /// Logical size in bytes. 0 for folders (their total is computed), links and skipped items.
    pub size: u64,
    /// Allocated size in bytes. 0 for a cloud placeholder.
    pub allocated: u64,
    /// UTC seconds since 1970, if known.
    pub modified: Option<i64>,
    pub cloud_placeholder: bool,
    /// Where a link points, if it could be read (AC-5.6).
    pub link_target: Option<PathBuf>,
}

impl<'a> NewEntry<'a> {
    /// A normal entry of `kind` with everything else zero or empty.
    pub fn new(name: &'a OsStr, kind: NodeKind) -> Self {
        Self {
            name,
            kind,
            status: NodeStatus::Normal,
            size: 0,
            allocated: 0,
            modified: None,
            cloud_placeholder: false,
            link_target: None,
        }
    }

    pub fn file(name: &'a OsStr, size: u64, allocated: u64, modified: Option<i64>) -> Self {
        Self {
            size,
            allocated,
            modified,
            ..Self::new(name, NodeKind::File)
        }
    }

    pub fn folder(name: &'a OsStr, modified: Option<i64>) -> Self {
        Self {
            modified,
            ..Self::new(name, NodeKind::Folder)
        }
    }

    pub fn link(name: &'a OsStr, target: Option<PathBuf>, modified: Option<i64>) -> Self {
        Self {
            modified,
            link_target: target,
            ..Self::new(name, NodeKind::Link)
        }
    }

    /// A folder that is listed but not read, with the reason.
    pub fn skipped_folder(name: &'a OsStr, status: NodeStatus, modified: Option<i64>) -> Self {
        Self {
            status,
            modified,
            ..Self::new(name, NodeKind::Folder)
        }
    }
}

/// What a scan knows about itself when it ends.
#[derive(Debug, Clone, Copy)]
pub struct FinishInfo {
    pub state: ResultState,
    pub elapsed: Duration,
    pub taken_at: SystemTime,
}

impl FinishInfo {
    pub fn complete(elapsed: Duration) -> Self {
        Self {
            state: ResultState::Complete,
            elapsed,
            taken_at: SystemTime::now(),
        }
    }

    pub fn partial(reason: PartialReason, elapsed: Duration) -> Self {
        Self {
            state: ResultState::Partial(reason),
            elapsed,
            taken_at: SystemTime::now(),
        }
    }
}

/// How serious the memory use is (specs, "Memory").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryLevel {
    Ok,
    /// At or above 2 GB.
    Warning,
    /// At or above 4 GB.
    Limit,
}

/// The arena for one result. Build it with [`add_children`](Self::add_children), then call
/// [`finish`](Self::finish) once. After that it is read-only.
pub struct ScanTree {
    summary: ResultSummary,
    root_path: PathBuf,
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
    /// `name_start[i]..name_start[i + 1]` is the name of node `i`. One extra slot at the end
    /// is kept up to date, so no fix-up is needed in `finish`.
    name_start: Vec<u32>,
    names: String,
    link_targets: HashMap<NodeId, PathBuf>,
    /// Running total of the bytes the link targets take, so `memory_bytes` does not walk them.
    link_bytes: usize,
    memory_limit: u64,
    finished: bool,
}

/// `modified` value for "unknown" inside the arena.
const NO_TIME: i64 = i64::MIN;

impl ScanTree {
    /// Starts a tree whose root is the scanned folder `root_path`. `modified` is the root's
    /// own date, if known. `capacity` is the number of entries expected (0 if unknown).
    pub fn new(
        root_path: PathBuf,
        scan_kind: ScanKind,
        mode: ScanMode,
        whole_drive: bool,
        modified: Option<i64>,
        capacity: usize,
    ) -> Self {
        let mut t = Self {
            summary: ResultSummary {
                root: 0,
                path: root_path.clone(),
                scan_kind,
                mode,
                state: ResultState::Complete,
                approximate: scan_kind == ScanKind::Quick,
                total_size: 0,
                total_allocated: 0,
                file_count: 0,
                folder_count: 0,
                taken_at: SystemTime::now(),
                elapsed: Duration::ZERO,
                whole_drive,
                no_access_count: 0,
                skipped_count: 0,
            },
            root_path: root_path.clone(),
            parent: Vec::with_capacity(capacity.max(1)),
            first_child: Vec::with_capacity(capacity.max(1)),
            child_count: Vec::with_capacity(capacity.max(1)),
            kind: Vec::with_capacity(capacity.max(1)),
            status: Vec::with_capacity(capacity.max(1)),
            placeholder: Vec::with_capacity(capacity.max(1)),
            size: Vec::with_capacity(capacity.max(1)),
            allocated: Vec::with_capacity(capacity.max(1)),
            items: Vec::with_capacity(capacity.max(1)),
            modified: Vec::with_capacity(capacity.max(1)),
            name_start: Vec::with_capacity(capacity.max(1) + 1),
            names: String::with_capacity(capacity.saturating_mul(16)),
            link_targets: HashMap::new(),
            link_bytes: 0,
            memory_limit: MEMORY_HARD_CAP_BYTES,
            finished: false,
        };
        let root_name = root_path.to_string_lossy().into_owned();
        t.name_start.push(0);
        t.push_node(
            0,
            &root_name,
            NodeKind::Folder,
            NodeStatus::Normal,
            0,
            0,
            modified,
            false,
        );
        t
    }

    /// Changes the byte limit for [`add_children`](Self::add_children). The default is the
    /// 4 GB hard cap.
    pub fn set_memory_limit(&mut self, bytes: u64) {
        self.memory_limit = bytes;
    }

    // -- building ---------------------------------------------------------------------

    /// Adds all children of folder `parent` and returns their ids (a contiguous range).
    ///
    /// Errors: [`CoreError::UnknownNode`] for an unknown `parent`; [`CoreError::InvalidInput`]
    /// if `parent` is not a normal folder, already has children, or the tree is finished;
    /// [`CoreError::MemoryLimit`] if the entries would not fit under the memory limit (the
    /// tree is left unchanged).
    pub fn add_children(
        &mut self,
        parent: NodeId,
        entries: &[NewEntry<'_>],
    ) -> Result<Range<NodeId>, CoreError> {
        if self.finished {
            return Err(CoreError::InvalidInput(
                "the result is already finished".into(),
            ));
        }
        let p = parent as usize;
        if p >= self.kind.len() {
            return Err(CoreError::UnknownNode(parent));
        }
        if self.kind[p] != NodeKind::Folder || self.status[p] != NodeStatus::Normal {
            return Err(CoreError::InvalidInput(
                "only a normal folder can have children".into(),
            ));
        }
        if self.child_count[p] != 0 {
            return Err(CoreError::InvalidInput(
                "this folder already has its children".into(),
            ));
        }
        if entries.is_empty() {
            let at = self.kind.len() as NodeId;
            return Ok(at..at);
        }
        // Check the limits before changing anything. Names are counted at their byte size
        // (a lossy name can only be a little longer; the limit is a safety net, not exact).
        let add_nodes = entries.len() as u64;
        let add_names: u64 = entries.iter().map(|e| e.name.len() as u64).sum();
        if (self.kind.len() as u64) + add_nodes >= u64::from(u32::MAX)
            || (self.names.len() as u64) + add_names >= u64::from(u32::MAX)
            || self.projected_memory_bytes()
                + add_nodes * (BYTES_PER_NODE + INDEX_BYTES_PER_ENTRY)
                + add_names
                > self.memory_limit
        {
            return Err(CoreError::MemoryLimit);
        }

        let first = self.kind.len() as NodeId;
        self.first_child[p] = first;
        self.child_count[p] = entries.len() as u32;
        for e in entries {
            let id = self.kind.len() as NodeId;
            let name = e.name.to_string_lossy();
            self.push_node(
                parent,
                &name,
                e.kind,
                e.status,
                e.size,
                e.allocated,
                e.modified,
                e.cloud_placeholder,
            );
            if let Some(target) = &e.link_target {
                self.link_bytes += target.as_os_str().len() + 64;
                self.link_targets.insert(id, target.clone());
            }
        }
        Ok(first..first + entries.len() as NodeId)
    }

    /// Marks a folder that could not be opened after it was already added (AC-2.3).
    /// The folder must have no children yet.
    pub fn mark_status(&mut self, id: NodeId, status: NodeStatus) -> Result<(), CoreError> {
        if self.finished {
            return Err(CoreError::InvalidInput(
                "the result is already finished".into(),
            ));
        }
        let i = id as usize;
        if i >= self.kind.len() {
            return Err(CoreError::UnknownNode(id));
        }
        if self.child_count[i] != 0 {
            return Err(CoreError::InvalidInput(
                "a folder with children cannot be marked skipped".into(),
            ));
        }
        self.status[i] = status;
        Ok(())
    }

    /// Replaces the sizes of a file entry before [`finish`](Self::finish). The scanner uses it for
    /// hard links: the second and later names of one file get `0, 0` so the file counts once, and
    /// the first name gets the sizes read from the file itself (AC-3.2).
    pub fn set_file_sizes(
        &mut self,
        id: NodeId,
        size: u64,
        allocated: u64,
    ) -> Result<(), CoreError> {
        if self.finished {
            return Err(CoreError::InvalidInput(
                "the result is already finished".into(),
            ));
        }
        let i = id as usize;
        if i >= self.kind.len() {
            return Err(CoreError::UnknownNode(id));
        }
        if self.kind[i] != NodeKind::File {
            return Err(CoreError::InvalidInput(
                "only a file has its own size".into(),
            ));
        }
        self.size[i] = size;
        self.allocated[i] = if self.placeholder[i] { 0 } else { allocated };
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_node(
        &mut self,
        parent: NodeId,
        name: &str,
        kind: NodeKind,
        status: NodeStatus,
        size: u64,
        allocated: u64,
        modified: Option<i64>,
        placeholder: bool,
    ) {
        self.parent.push(parent);
        self.first_child.push(0);
        self.child_count.push(0);
        self.kind.push(kind);
        self.status.push(status);
        self.placeholder.push(placeholder);
        self.size.push(size);
        self.allocated.push(if placeholder { 0 } else { allocated });
        self.items.push(0);
        self.modified.push(modified.unwrap_or(NO_TIME));
        self.names.push_str(name);
        self.name_start.push(self.names.len() as u32);
    }

    /// Computes folder totals (size, allocated size, item counts) and the summary. Call once,
    /// when the scan ends, whether it ended normally or partially. Safe to call on an empty tree.
    pub fn finish(&mut self, info: FinishInfo) {
        if self.finished {
            return;
        }
        let n = self.kind.len();
        for i in (1..n).rev() {
            let p = self.parent[i] as usize;
            self.size[p] += self.size[i];
            self.allocated[p] += self.allocated[i];
            self.items[p] = self.items[p]
                .saturating_add(self.items[i])
                .saturating_add(1);
        }
        let (mut files, mut folders) = (0u64, 0u64);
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
        let (mut no_access, mut skipped) = (0u64, 0u64);
        for s in &self.status {
            match s {
                NodeStatus::Normal => {}
                NodeStatus::NoAccess => no_access += 1,
                NodeStatus::SkippedProtected
                | NodeStatus::SkippedCloud
                | NodeStatus::SkippedLoop => skipped += 1,
            }
        }
        self.summary.no_access_count = no_access;
        self.summary.skipped_count = skipped;
        self.summary.state = info.state;
        self.summary.elapsed = info.elapsed;
        self.summary.taken_at = info.taken_at;
        self.finished = true;
    }

    // -- reading ----------------------------------------------------------------------

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Number of entries, root included.
    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_empty()
    }

    /// Summary of the result. Totals are filled in by [`finish`](Self::finish).
    pub fn summary(&self) -> ResultSummary {
        self.summary.clone()
    }

    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    /// Files and folders found so far (not links, not the root's own entry counted twice):
    /// live counters for the progress display.
    pub fn counts_so_far(&self) -> (u64, u64) {
        let (mut files, mut folders) = (0, 0);
        for k in &self.kind {
            match k {
                NodeKind::File => files += 1,
                NodeKind::Folder => folders += 1,
                NodeKind::Link => {}
            }
        }
        (files, folders)
    }

    pub fn name(&self, id: NodeId) -> Option<&str> {
        let i = id as usize;
        (i < self.kind.len())
            .then(|| &self.names[self.name_start[i] as usize..self.name_start[i + 1] as usize])
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let i = id as usize;
        (i > 0 && i < self.kind.len()).then(|| self.parent[i])
    }

    /// Ids of the children of `id`, as a range. Empty for files, links and skipped folders.
    pub fn children(&self, id: NodeId) -> Range<NodeId> {
        let i = id as usize;
        if i >= self.kind.len() {
            return 0..0;
        }
        let first = self.first_child[i];
        first..first + self.child_count[i]
    }

    pub fn kind(&self, id: NodeId) -> Option<NodeKind> {
        self.kind.get(id as usize).copied()
    }

    pub fn status(&self, id: NodeId) -> Option<NodeStatus> {
        self.status.get(id as usize).copied()
    }

    pub fn size(&self, id: NodeId) -> Option<u64> {
        self.size.get(id as usize).copied()
    }

    pub fn allocated(&self, id: NodeId) -> Option<u64> {
        self.allocated.get(id as usize).copied()
    }

    pub fn item_count(&self, id: NodeId) -> Option<u64> {
        self.items.get(id as usize).map(|&n| u64::from(n))
    }

    pub fn modified(&self, id: NodeId) -> Option<i64> {
        self.modified
            .get(id as usize)
            .copied()
            .filter(|&t| t != NO_TIME)
    }

    pub fn is_cloud_placeholder(&self, id: NodeId) -> Option<bool> {
        self.placeholder.get(id as usize).copied()
    }

    pub fn link_target(&self, id: NodeId) -> Option<&Path> {
        self.link_targets.get(&id).map(PathBuf::as_path)
    }

    /// Everything the UI draws for one entry.
    pub fn info(&self, id: NodeId) -> Option<NodeInfo> {
        let i = id as usize;
        if i >= self.kind.len() {
            return None;
        }
        Some(NodeInfo {
            id,
            parent: (i != 0).then(|| self.parent[i]),
            name: self.name(id)?.to_owned(),
            kind: self.kind[i],
            status: self.status[i],
            size: self.size[i],
            allocated: self.allocated[i],
            item_count: u64::from(self.items[i]),
            modified: self.modified(id),
            link_target: self.link_targets.get(&id).cloned(),
            cloud_placeholder: self.placeholder[i],
        })
    }

    /// Full location, root path first. Built with `Path::join`, so it uses the separator of the
    /// platform. Lossy for names that are not valid text. Never shortened (AC-6.4).
    pub fn full_path(&self, id: NodeId) -> Option<String> {
        if id as usize >= self.kind.len() {
            return None;
        }
        let mut names = Vec::new();
        let mut cur = id;
        while cur != 0 {
            names.push(self.name(cur)?);
            cur = self.parent[cur as usize];
        }
        let mut p = self.root_path.clone();
        for n in names.iter().rev() {
            p.push(n);
        }
        Some(p.to_string_lossy().into_owned())
    }

    /// Root first, the node itself last (AC-6.2).
    pub fn breadcrumb(&self, id: NodeId) -> Vec<Crumb> {
        let mut out = Vec::new();
        if id as usize >= self.kind.len() {
            return out;
        }
        let mut cur = id;
        loop {
            out.push(Crumb {
                id: cur,
                name: self.name(cur).unwrap_or_default().to_owned(),
            });
            if cur == 0 {
                break;
            }
            cur = self.parent[cur as usize];
        }
        out.reverse();
        out
    }

    /// True if `id` is `root` or lies below it.
    pub fn is_under(&self, mut id: NodeId, root: NodeId) -> bool {
        if id as usize >= self.kind.len() {
            return false;
        }
        loop {
            if id == root {
                return true;
            }
            if id == 0 {
                return false;
            }
            id = self.parent[id as usize];
        }
    }

    // -- memory -----------------------------------------------------------------------

    /// Bytes held by the arena (reserved capacity, not only used). Used for the 2 GB warning
    /// and the 4 GB stop.
    pub fn memory_bytes(&self) -> u64 {
        use std::mem::size_of;
        let nodes = self.parent.capacity() * size_of::<NodeId>()
            + self.first_child.capacity() * size_of::<NodeId>()
            + self.child_count.capacity() * size_of::<u32>()
            + self.kind.capacity() * size_of::<NodeKind>()
            + self.status.capacity() * size_of::<NodeStatus>()
            + self.placeholder.capacity() * size_of::<bool>()
            + self.size.capacity() * size_of::<u64>()
            + self.allocated.capacity() * size_of::<u64>()
            + self.items.capacity() * size_of::<u32>()
            + self.modified.capacity() * size_of::<i64>()
            + self.name_start.capacity() * size_of::<u32>();
        (nodes + self.names.capacity() + self.link_bytes) as u64
    }

    /// [`memory_bytes`](Self::memory_bytes) plus what the search and sort index of this result
    /// will hold once it is built ([`INDEX_BYTES_PER_ENTRY`] per entry). This is the figure the
    /// 2 GB warning and the 4 GB cap use, so they follow what the process really holds (N2).
    pub fn projected_memory_bytes(&self) -> u64 {
        self.memory_bytes() + self.len() as u64 * INDEX_BYTES_PER_ENTRY
    }

    /// Frees reserved but unused capacity. Call it after [`finish`](Self::finish) for a result
    /// that stays in memory.
    pub fn shrink(&mut self) {
        self.parent.shrink_to_fit();
        self.first_child.shrink_to_fit();
        self.child_count.shrink_to_fit();
        self.kind.shrink_to_fit();
        self.status.shrink_to_fit();
        self.placeholder.shrink_to_fit();
        self.size.shrink_to_fit();
        self.allocated.shrink_to_fit();
        self.items.shrink_to_fit();
        self.modified.shrink_to_fit();
        self.name_start.shrink_to_fit();
        self.names.shrink_to_fit();
        self.link_targets.shrink_to_fit();
    }

    pub fn memory_level(&self) -> MemoryLevel {
        let b = self.projected_memory_bytes();
        if b >= MEMORY_HARD_CAP_BYTES {
            MemoryLevel::Limit
        } else if b >= MEMORY_WARNING_BYTES {
            MemoryLevel::Warning
        } else {
            MemoryLevel::Ok
        }
    }
}

impl QueryData for ScanTree {
    fn entry_count(&self) -> usize {
        self.kind.len()
    }
    fn parent_of(&self, id: NodeId) -> NodeId {
        self.parent[id as usize]
    }
    fn children_of(&self, id: NodeId) -> Range<NodeId> {
        let i = id as usize;
        let first = self.first_child[i];
        first..first + self.child_count[i]
    }
    fn name_of(&self, id: NodeId) -> &str {
        let i = id as usize;
        &self.names[self.name_start[i] as usize..self.name_start[i + 1] as usize]
    }
    fn size_of(&self, id: NodeId) -> u64 {
        self.size[id as usize]
    }
    fn items_of(&self, id: NodeId) -> u64 {
        u64::from(self.items[id as usize])
    }
    fn modified_of(&self, id: NodeId) -> i64 {
        // `NO_TIME` is `i64::MIN`, which is what the engine expects for "unknown".
        self.modified[id as usize]
    }
    fn node_info(&self, id: NodeId) -> Option<NodeInfo> {
        self.info(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    fn tree() -> ScanTree {
        ScanTree::new(
            PathBuf::from("root"),
            ScanKind::Full,
            ScanMode::Performance,
            false,
            Some(1_000),
            0,
        )
    }

    /// root: a (folder: x 100/4096, y 5000/8192), b.txt 10/4096, link, cloud placeholder, locked folder
    fn sample() -> ScanTree {
        let mut t = tree();
        let (a, b, l, c, locked, loopd) = (
            os("a"),
            os("b.txt"),
            os("lnk"),
            os("cloud.docx"),
            os("locked"),
            os("again"),
        );
        let mut cloud = NewEntry::file(&c, 777, 4096, Some(5));
        cloud.cloud_placeholder = true;
        let r = t
            .add_children(
                0,
                &[
                    NewEntry::folder(&a, Some(10)),
                    NewEntry::file(&b, 10, 4096, Some(20)),
                    NewEntry::link(&l, Some(PathBuf::from("elsewhere")), None),
                    cloud,
                    NewEntry::skipped_folder(&locked, NodeStatus::NoAccess, None),
                    NewEntry::skipped_folder(&loopd, NodeStatus::SkippedLoop, None),
                ],
            )
            .unwrap();
        assert_eq!(r, 1..7);
        let (x, y) = (os("x"), os("y"));
        t.add_children(
            1,
            &[
                NewEntry::file(&x, 100, 4096, Some(1)),
                NewEntry::file(&y, 5000, 8192, Some(2)),
            ],
        )
        .unwrap();
        t.finish(FinishInfo::complete(Duration::from_secs(2)));
        t
    }

    #[test]
    fn totals_counts_and_flags() {
        let t = sample();
        assert_eq!(t.len(), 9);
        let s = t.summary();
        assert_eq!(s.total_size, 100 + 5000 + 10 + 777);
        // The placeholder counts 0 on disk, the folder entries add nothing.
        assert_eq!(s.total_allocated, 4096 + 8192 + 4096);
        assert_eq!(s.file_count, 4);
        assert_eq!(s.folder_count, 4); // root, a, locked, again
        assert_eq!(s.state, ResultState::Complete);
        assert!(!s.approximate);
        assert_eq!(s.elapsed, Duration::from_secs(2));
        // Folder `a` and the root.
        assert_eq!(t.size(1), Some(5100));
        assert_eq!(t.item_count(1), Some(2));
        assert_eq!(t.item_count(0), Some(8));
        // Files, links and skipped folders have no items.
        assert_eq!(t.item_count(2), Some(0));
        assert_eq!(t.item_count(5), Some(0));
        // Flags.
        let cloud = t.info(4).unwrap();
        assert!(cloud.cloud_placeholder);
        assert_eq!(cloud.allocated, 0);
        assert_eq!(cloud.size, 777);
        assert_eq!(t.status(5), Some(NodeStatus::NoAccess));
        assert_eq!(t.status(6), Some(NodeStatus::SkippedLoop));
        assert_eq!(t.kind(3), Some(NodeKind::Link));
        assert_eq!(t.link_target(3), Some(Path::new("elsewhere")));
        assert_eq!(
            t.info(3).unwrap().link_target,
            Some(PathBuf::from("elsewhere"))
        );
        assert_eq!(t.modified(3), None);
        assert_eq!(t.modified(2), Some(20));
        assert_eq!(t.modified(0), Some(1_000));
    }

    #[test]
    fn children_are_contiguous_and_parents_come_first() {
        let t = sample();
        assert_eq!(t.children(0), 1..7);
        assert_eq!(t.children(1), 7..9);
        assert!(t.children(2).is_empty());
        assert!(t.children(99).is_empty());
        for id in 1..t.len() as NodeId {
            assert!(t.parent(id).unwrap() < id);
        }
        assert_eq!(t.parent(0), None);
        assert_eq!(t.parent(7), Some(1));
        assert!(t.is_under(8, 1));
        assert!(t.is_under(8, 0));
        assert!(!t.is_under(2, 1));
    }

    #[test]
    fn names_paths_and_breadcrumbs() {
        let t = sample();
        assert_eq!(t.name(0), Some("root"));
        assert_eq!(t.name(8), Some("y"));
        assert_eq!(t.name(99), None);
        let expected: PathBuf = ["root", "a", "y"].iter().collect();
        assert_eq!(
            t.full_path(8),
            Some(expected.to_string_lossy().into_owned())
        );
        assert_eq!(t.full_path(0), Some("root".to_owned()));
        assert_eq!(t.full_path(99), None);
        let crumbs = t.breadcrumb(8);
        assert_eq!(
            crumbs.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["root", "a", "y"]
        );
        assert_eq!(crumbs.last().unwrap().id, 8);
        assert!(t.breadcrumb(99).is_empty());
    }

    #[test]
    fn very_long_names_are_kept_in_full() {
        let long = "n".repeat(255);
        let mut t = tree();
        let name = os(&long);
        t.add_children(0, &[NewEntry::folder(&name, None)]).unwrap();
        let inner = os(&"m".repeat(255));
        t.add_children(1, &[NewEntry::file(&inner, 1, 1, None)])
            .unwrap();
        t.finish(FinishInfo::complete(Duration::ZERO));
        assert_eq!(t.name(1).unwrap().len(), 255);
        assert_eq!(t.info(2).unwrap().name.len(), 255);
        let path = t.full_path(2).unwrap();
        assert!(path.len() > 510);
    }

    #[test]
    fn unicode_names_round_trip() {
        let mut t = tree();
        let n = os("résumé 日本語 🙂");
        t.add_children(0, &[NewEntry::file(&n, 1, 4096, None)])
            .unwrap();
        assert_eq!(t.name(1), Some("résumé 日本語 🙂"));
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_text_are_stored_lossily() {
        use std::os::unix::ffi::OsStringExt;
        let mut t = tree();
        let n = OsString::from_vec(vec![b'a', 0xFF, b'b']);
        t.add_children(0, &[NewEntry::file(&n, 1, 1, None)])
            .unwrap();
        assert_eq!(t.name(1), Some("a\u{FFFD}b"));
    }

    #[test]
    fn building_rules() {
        let mut t = tree();
        let f = os("f");
        // Empty listing is fine and leaves the folder without children.
        assert_eq!(t.add_children(0, &[]).unwrap(), 1..1);
        t.add_children(
            0,
            &[
                NewEntry::file(&f, 1, 1, None),
                NewEntry::folder(&os("d"), None),
            ],
        )
        .unwrap();
        // A second listing for the same folder is refused.
        assert!(matches!(
            t.add_children(0, &[NewEntry::file(&f, 1, 1, None)]),
            Err(CoreError::InvalidInput(_))
        ));
        // A file cannot have children; an unknown parent is reported.
        assert!(matches!(
            t.add_children(1, &[NewEntry::file(&f, 1, 1, None)]),
            Err(CoreError::InvalidInput(_))
        ));
        assert_eq!(
            t.add_children(50, &[NewEntry::file(&f, 1, 1, None)]),
            Err(CoreError::UnknownNode(50))
        );
        // A folder marked no-access cannot get children; one with children cannot be marked.
        t.mark_status(2, NodeStatus::NoAccess).unwrap();
        assert!(t
            .add_children(2, &[NewEntry::file(&f, 1, 1, None)])
            .is_err());
        assert!(t.mark_status(0, NodeStatus::NoAccess).is_err());
        assert_eq!(
            t.mark_status(77, NodeStatus::NoAccess),
            Err(CoreError::UnknownNode(77))
        );
        // Finished trees are read-only.
        t.finish(FinishInfo::partial(
            PartialReason::Cancelled,
            Duration::from_secs(1),
        ));
        assert!(t.is_finished());
        assert!(t.add_children(0, &[]).is_err());
        assert!(t.mark_status(2, NodeStatus::Normal).is_err());
        assert_eq!(
            t.summary().state,
            ResultState::Partial(PartialReason::Cancelled)
        );
        // A second finish changes nothing.
        t.finish(FinishInfo::complete(Duration::from_secs(9)));
        assert_eq!(
            t.summary().state,
            ResultState::Partial(PartialReason::Cancelled)
        );
    }

    #[test]
    fn hard_link_sizes_can_be_corrected_before_finish() {
        let mut t = tree();
        let (a, b, d) = (os("a"), os("b"), os("dir"));
        t.add_children(
            0,
            &[
                NewEntry::file(&a, 100, 4096, None),
                NewEntry::file(&b, 100, 4096, None),
                NewEntry::folder(&d, None),
            ],
        )
        .unwrap();
        // The second name of the same file counts nothing; the first gets the true size.
        t.set_file_sizes(2, 0, 0).unwrap();
        t.set_file_sizes(1, 150, 8192).unwrap();
        assert_eq!(
            t.set_file_sizes(3, 1, 1),
            Err(CoreError::InvalidInput(
                "only a file has its own size".into()
            ))
        );
        assert_eq!(t.set_file_sizes(40, 1, 1), Err(CoreError::UnknownNode(40)));
        t.finish(FinishInfo::complete(Duration::ZERO));
        assert_eq!(t.summary().total_size, 150);
        assert_eq!(t.summary().total_allocated, 8192);
        assert!(t.set_file_sizes(1, 1, 1).is_err());
    }

    #[test]
    fn empty_tree_finishes() {
        let mut t = tree();
        t.finish(FinishInfo::complete(Duration::ZERO));
        let s = t.summary();
        assert_eq!((s.total_size, s.file_count, s.folder_count), (0, 0, 1));
        assert_eq!(t.item_count(0), Some(0));
    }

    #[test]
    fn projected_memory_adds_the_index_per_entry() {
        // N2: the cap and the warning count the search and sort index before it is built.
        let mut t = tree();
        let names: Vec<OsString> = (0..500).map(|i| os(&format!("file{i}.txt"))).collect();
        let entries: Vec<NewEntry<'_>> = names
            .iter()
            .map(|n| NewEntry::file(n, 1, 1, Some(1)))
            .collect();
        t.add_children(0, &entries).unwrap();
        assert_eq!(
            t.projected_memory_bytes(),
            t.memory_bytes() + t.len() as u64 * INDEX_BYTES_PER_ENTRY
        );
        // A limit that fits the arena alone but not the arena plus its index refuses.
        let mut tight = tree();
        tight.set_memory_limit(tight.projected_memory_bytes() + 500 * BYTES_PER_NODE + 10_000);
        let len = tight.len();
        assert_eq!(tight.add_children(0, &entries), Err(CoreError::MemoryLimit));
        assert_eq!(tight.len(), len);
    }

    #[test]
    fn quick_scan_is_approximate() {
        let t = ScanTree::new(
            PathBuf::from("r"),
            ScanKind::Quick,
            ScanMode::Normal,
            true,
            None,
            4,
        );
        let s = t.summary();
        assert!(s.approximate);
        assert!(s.whole_drive);
        assert_eq!(t.modified(0), None);
    }

    #[test]
    fn memory_accounting_and_limit() {
        let mut t = tree();
        let before = t.memory_bytes();
        assert_eq!(t.memory_level(), MemoryLevel::Ok);
        let names: Vec<OsString> = (0..1000).map(|i| os(&format!("file-{i:05}.dat"))).collect();
        let entries: Vec<NewEntry<'_>> = names
            .iter()
            .map(|n| NewEntry::file(n, 10, 4096, Some(1)))
            .collect();
        t.add_children(0, &entries).unwrap();
        let after = t.memory_bytes();
        assert!(after > before);
        // Per-node cost stays small (a few dozen bytes plus the name).
        let per_node = (after - before) / 1000;
        assert!(per_node < 120, "per node {per_node}");
        // A tight limit refuses and leaves the tree unchanged.
        let mut tight = tree();
        tight.set_memory_limit(tight.memory_bytes() + 100);
        let len = tight.len();
        assert_eq!(tight.add_children(0, &entries), Err(CoreError::MemoryLimit));
        assert_eq!(tight.len(), len);
        assert_eq!(tight.children(0), 0..0);
        // After shrinking, memory does not grow.
        t.finish(FinishInfo::complete(Duration::ZERO));
        let b = t.memory_bytes();
        t.shrink();
        assert!(t.memory_bytes() <= b);
    }

    #[test]
    fn large_tree_stays_small() {
        // 1,000,000 files in 5,000 folders of 200: well under 200 bytes per entry.
        let mut t = ScanTree::new(
            PathBuf::from("big"),
            ScanKind::Full,
            ScanMode::Performance,
            false,
            None,
            0,
        );
        let folder_names: Vec<OsString> = (0..5000).map(|i| os(&format!("dir-{i:04}"))).collect();
        let fentries: Vec<NewEntry<'_>> = folder_names
            .iter()
            .map(|n| NewEntry::folder(n, Some(1)))
            .collect();
        t.add_children(0, &fentries).unwrap();
        let file_names: Vec<OsString> = (0..200)
            .map(|i| os(&format!("document-{i:03}.dat")))
            .collect();
        let files: Vec<NewEntry<'_>> = file_names
            .iter()
            .map(|n| NewEntry::file(n, 1000, 4096, Some(1)))
            .collect();
        for f in 1..=5000u32 {
            t.add_children(f, &files).unwrap();
        }
        t.finish(FinishInfo::complete(Duration::ZERO));
        t.shrink();
        assert_eq!(t.len(), 1 + 5000 + 1_000_000);
        assert_eq!(t.summary().total_size, 1_000_000_000);
        assert_eq!(t.item_count(0), Some(1_005_000));
        let per = t.memory_bytes() / t.len() as u64;
        assert!(per < 100, "bytes per entry {per}");
        assert_eq!(t.memory_level(), MemoryLevel::Ok);
    }

    #[test]
    fn memory_bytes_counts_link_targets_with_a_running_total() {
        // Minor 1: no walk over the links on every call; the figure still grows with them.
        let mut t = tree();
        let before = t.memory_bytes();
        let names: Vec<OsString> = (0..50).map(|i| os(&format!("l{i}"))).collect();
        let entries: Vec<NewEntry> = names
            .iter()
            .map(|n| NewEntry::link(n, Some(PathBuf::from("0123456789")), None))
            .collect();
        t.add_children(0, &entries).unwrap();
        assert_eq!(t.link_bytes, 50 * (10 + 64));
        assert!(t.memory_bytes() >= before + 50 * 74);
    }
}
