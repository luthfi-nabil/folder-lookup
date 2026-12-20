//! Saved scan versions (task B11, AC-10.1, AC-10.3, AC-13.6).
//!
//! [`HistoryStore`] keeps, for every scanned path, the [`KEPT_VERSIONS`] (3) newest versions as
//! small files in the history folder of the app-data folder (`platform::app_dirs().history`).
//! Only a complete full scan is saved: a quick scan (approximate) and a partial scan (cancelled,
//! limit, memory, disconnected) are not, so a good version is never pushed out and unscanned items
//! never look removed (user decision 2026-12-19).
//!
//! * **Nothing is held in memory.** [`HistoryStore::save`] reads the finished tree and writes a
//!   file; [`HistoryService::compare`] reads both chosen versions from disk (AC-10.3) and drops
//!   them again. The current result stays in the scan result, not here.
//! * **Format** (`<key>_<id>.flh`, little endian): a header (magic `FLHIST1\n`, body length, entry
//!   count, time, total size, item count, the scanned path, a checksum of the header), the body
//!   (one record per tree entry in tree order: distance to the parent as a varint, a flag byte
//!   with kind and status, the size as a varint, the name) and a checksum of the body. Names are
//!   stored once per entry, not as full paths, which makes about 20 bytes per entry (1,000,000
//!   entries: about 20 MB per version). Compression is not used: the tree layout already avoids
//!   the repeated path prefixes, a compressor would need a new crate and would make comparing a
//!   million-entry scan slower, and three versions of even a huge scan stay near 60 MB. The magic
//!   carries a version digit, so compression can be added later without breaking old files.
//! * **A damaged file is skipped.** [`HistoryService::versions`] lists only files whose header is
//!   intact and whose length matches the header. A file whose body fails its checksum is found
//!   when it is read for a comparison and reported as an error for that comparison only; the other
//!   versions keep working.
//! * **Writes** go to a temporary file and are renamed, so a crash leaves the old versions alone.
//!   Only files inside the history folder are written or removed (the oldest version, when a
//!   fourth arrives). Nothing in a scanned folder is touched.

use std::fs;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::compare;
use super::contract::{
    CompareRequest, CompareResult, CoreError, HistoryService, NodeId, NodeKind, NodeStatus,
    ResultState, ScanKind, VersionInfo, KEPT_VERSIONS,
};
use super::paths::normalize;
use super::tree::ScanTree;
use crate::platform;

const MAGIC: &[u8; 8] = b"FLHIST1\n";
const EXTENSION: &str = "flh";
/// A path in a header longer than this is treated as damage.
const MAX_PATH_BYTES: u32 = 64 * 1024;

/// The history folder and the rules for one platform. Cheap to clone.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    dir: PathBuf,
    case_insensitive: bool,
    keep: usize,
}

impl HistoryStore {
    /// A store in `dir` (created on the first save). `case_insensitive` decides whether
    /// `C:\Data` and `c:\data` are one path.
    pub fn new(dir: PathBuf, case_insensitive: bool) -> Self {
        Self {
            dir,
            case_insensitive,
            keep: KEPT_VERSIONS,
        }
    }

    /// The store of this platform, in the app-data folder. `None` when the platform gives no
    /// such folder.
    pub fn for_platform() -> Option<Self> {
        let dirs = platform::current().app_dirs()?;
        Some(Self::new(
            dirs.history,
            platform::current().paths_are_case_insensitive(),
        ))
    }

    /// The folder the versions live in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Saves `tree` as a new version of its path, if it qualifies: a finished, complete, full
    /// scan. Returns `Ok(None)` when it does not qualify (nothing is written). Keeps the 3 newest
    /// versions of that path and removes older ones.
    pub fn save(&self, tree: &ScanTree) -> Result<Option<VersionInfo>, CoreError> {
        let s = tree.summary();
        if !tree.is_finished()
            || s.scan_kind != ScanKind::Full
            || s.approximate
            || s.state != ResultState::Complete
        {
            return Ok(None);
        }
        let path = tree.root_path().to_path_buf();
        let key = self.key_of(&path);
        let id = self.listing(&key).iter().map(|f| f.id).max().unwrap_or(0) + 1;
        let item_count = tree.item_count(0).unwrap_or(0);
        let info = VersionInfo {
            id,
            path: path.clone(),
            taken_at: s.taken_at,
            total_size: s.total_size,
            item_count,
        };
        let body = encode_body(tree);
        let header = Header {
            body_len: body.len() as u64,
            entries: tree.len() as u64,
            taken_secs: secs_of(s.taken_at),
            total_size: s.total_size,
            item_count,
            path: path.to_string_lossy().into_owned(),
        };
        let mut bytes = header.encode();
        bytes.extend_from_slice(&body);
        bytes.extend_from_slice(&fnv(&body).to_le_bytes());

        fs::create_dir_all(&self.dir).map_err(io_err)?;
        let target = self.file_path(&key, id);
        let temp = target.with_extension("tmp");
        let written = fs::write(&temp, &bytes).and_then(|()| fs::rename(&temp, &target));
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            return Err(io_err(e));
        }
        self.prune(&key, &path);
        Ok(Some(info))
    }

    /// Removes the versions of `path` beyond the newest `keep`. Damaged files are left alone.
    fn prune(&self, key: &str, path: &Path) {
        let mut valid: Vec<(u64, PathBuf)> = self
            .listing(key)
            .into_iter()
            .filter_map(|f| {
                let h = read_header_of(&f.path)?;
                self.same(&h.path, path).then_some((f.id, f.path))
            })
            .collect();
        valid.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
        for (_, p) in valid.into_iter().skip(self.keep) {
            let _ = fs::remove_file(p);
        }
    }

    fn same(&self, saved: &str, path: &Path) -> bool {
        self.key_text(Path::new(saved)) == self.key_text(path)
    }

    /// The text that names a path in file names and comparisons.
    fn key_text(&self, path: &Path) -> String {
        let mut out = String::new();
        for c in normalize(path).components() {
            let s = c.as_os_str().to_string_lossy();
            if self.case_insensitive {
                out.push_str(&s.to_lowercase());
            } else {
                out.push_str(&s);
            }
            out.push('\u{1}');
        }
        out
    }

    fn key_of(&self, path: &Path) -> String {
        format!("{:016x}", fnv(self.key_text(path).as_bytes()))
    }

    fn file_path(&self, key: &str, id: u64) -> PathBuf {
        self.dir.join(format!("{key}_{id:016x}.{EXTENSION}"))
    }

    /// Every file of this key in the folder, valid or not.
    fn listing(&self, key: &str) -> Vec<FileRef> {
        let Ok(rd) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let prefix = format!("{key}_");
        rd.flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let rest = name.strip_prefix(&prefix)?;
                let id_text = rest.strip_suffix(&format!(".{EXTENSION}"))?;
                let id = u64::from_str_radix(id_text, 16).ok()?;
                Some(FileRef { id, path: e.path() })
            })
            .collect()
    }

    /// The versions of `path` with an intact header, newest first, together with their files.
    fn valid_versions(&self, path: &Path) -> Vec<(VersionInfo, PathBuf)> {
        let mut out: Vec<(VersionInfo, PathBuf)> = self
            .listing(&self.key_of(path))
            .into_iter()
            .filter_map(|f| {
                let h = read_header_of(&f.path)?;
                if !self.same(&h.path, path) {
                    return None;
                }
                Some((h.version_info(f.id), f.path))
            })
            .collect();
        out.sort_by_key(|(v, _)| std::cmp::Reverse(v.id));
        out.truncate(self.keep);
        out
    }

    /// Reads one saved version completely and checks it. A damaged file is an error.
    pub fn load(&self, path: &Path, id: u64) -> Result<Snapshot, CoreError> {
        let (_, file) = self
            .valid_versions(path)
            .into_iter()
            .find(|(v, _)| v.id == id)
            .ok_or(CoreError::UnknownVersion(id))?;
        let bytes = fs::read(&file).map_err(io_err)?;
        Snapshot::decode(&bytes).ok_or_else(|| {
            CoreError::Io("This saved scan is damaged and cannot be compared.".into())
        })
    }
}

impl HistoryService for HistoryStore {
    fn versions(&self, path: &Path) -> Result<Vec<VersionInfo>, CoreError> {
        Ok(self
            .valid_versions(path)
            .into_iter()
            .map(|(v, _)| v)
            .collect())
    }

    fn compare(&self, request: &CompareRequest) -> Result<CompareResult, CoreError> {
        let versions = self.valid_versions(&request.path);
        if versions.len() < 2 || request.older == request.newer {
            return Err(CoreError::NeedTwoVersions);
        }
        let find = |id: u64| {
            versions
                .iter()
                .find(|(v, _)| v.id == id)
                .map(|(v, _)| v.clone())
                .ok_or(CoreError::UnknownVersion(id))
        };
        let (older, newer) = (find(request.older)?, find(request.newer)?);
        // Both versions come from disk, one after the other, and are dropped at the end.
        let old_snap = self.load(&request.path, older.id)?;
        let new_snap = self.load(&request.path, newer.id)?;
        let rows =
            compare::compare_snapshots(&old_snap, &new_snap, &newer.path, self.case_insensitive);
        let total_delta = i64::try_from(
            i128::from(newer.total_size) - i128::from(older.total_size),
        )
        .unwrap_or(if newer.total_size >= older.total_size {
            i64::MAX
        } else {
            i64::MIN
        });
        Ok(CompareResult {
            older,
            newer,
            rows,
            total_delta,
        })
    }
}

struct FileRef {
    id: u64,
    path: PathBuf,
}

fn io_err(e: io::Error) -> CoreError {
    CoreError::Io(format!(
        "The scan history could not be read or written: {e}"
    ))
}

fn secs_of(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

fn time_of(secs: i64) -> SystemTime {
    if secs >= 0 {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64)
    } else {
        SystemTime::UNIX_EPOCH - Duration::from_secs(secs.unsigned_abs())
    }
}

/// FNV-1a, 64 bit. Detects damage and builds file names; not a security measure.
fn fnv(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

struct Header {
    body_len: u64,
    entries: u64,
    taken_secs: i64,
    total_size: u64,
    item_count: u64,
    path: String,
}

impl Header {
    fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(64 + self.path.len());
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&self.body_len.to_le_bytes());
        b.extend_from_slice(&self.entries.to_le_bytes());
        b.extend_from_slice(&self.taken_secs.to_le_bytes());
        b.extend_from_slice(&self.total_size.to_le_bytes());
        b.extend_from_slice(&self.item_count.to_le_bytes());
        b.extend_from_slice(&(self.path.len() as u32).to_le_bytes());
        b.extend_from_slice(self.path.as_bytes());
        let sum = fnv(&b);
        b.extend_from_slice(&sum.to_le_bytes());
        b
    }

    /// Reads a header from the start of a file. `None` for anything that is not an intact header.
    /// Also returns the header's length in bytes.
    fn read(r: &mut impl Read) -> Option<(Self, u64)> {
        let mut fixed = [0u8; 8 + 8 * 5 + 4];
        r.read_exact(&mut fixed).ok()?;
        if &fixed[..8] != MAGIC {
            return None;
        }
        let u = |at: usize| u64::from_le_bytes(fixed[at..at + 8].try_into().unwrap());
        let (body_len, entries, taken, total_size, item_count) =
            (u(8), u(16), u(24) as i64, u(32), u(40));
        let path_len = u32::from_le_bytes(fixed[48..52].try_into().unwrap());
        if path_len > MAX_PATH_BYTES {
            return None;
        }
        let mut path = vec![0u8; path_len as usize];
        r.read_exact(&mut path).ok()?;
        let mut sum = [0u8; 8];
        r.read_exact(&mut sum).ok()?;
        let mut all = fixed.to_vec();
        all.extend_from_slice(&path);
        if fnv(&all) != u64::from_le_bytes(sum) {
            return None;
        }
        let len = all.len() as u64 + 8;
        Some((
            Self {
                body_len,
                entries,
                taken_secs: taken,
                total_size,
                item_count,
                path: String::from_utf8(path).ok()?,
            },
            len,
        ))
    }

    fn version_info(&self, id: u64) -> VersionInfo {
        VersionInfo {
            id,
            path: PathBuf::from(&self.path),
            taken_at: time_of(self.taken_secs),
            total_size: self.total_size,
            item_count: self.item_count,
        }
    }
}

/// The header of a file, if it is intact and the file has the length the header promises.
fn read_header_of(path: &Path) -> Option<Header> {
    let mut f = fs::File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let (h, header_len) = Header::read(&mut io::BufReader::new(&mut f))?;
    (header_len.checked_add(h.body_len)?.checked_add(8)? == file_len).then_some(h)
}

// ---------------------------------------------------------------------------
// Body
// ---------------------------------------------------------------------------

fn kind_code(k: NodeKind) -> u8 {
    match k {
        NodeKind::Folder => 0,
        NodeKind::File => 1,
        NodeKind::Link => 2,
    }
}

fn status_code(s: NodeStatus) -> u8 {
    match s {
        NodeStatus::Normal => 0,
        NodeStatus::SkippedProtected => 1,
        NodeStatus::SkippedCloud => 2,
        NodeStatus::SkippedLoop => 3,
        NodeStatus::NoAccess => 4,
    }
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn encode_body(tree: &ScanTree) -> Vec<u8> {
    let mut out = Vec::with_capacity(tree.len() * 20);
    for i in 0..tree.len() as NodeId {
        if i > 0 {
            let parent = tree.parent(i).unwrap_or(0);
            put_varint(&mut out, u64::from(i - parent));
        }
        let kind = tree.kind(i).unwrap_or(NodeKind::File);
        let status = tree.status(i).unwrap_or(NodeStatus::Normal);
        out.push(kind_code(kind) | (status_code(status) << 2));
        put_varint(&mut out, tree.size(i).unwrap_or(0));
        if i > 0 {
            let name = tree.name(i).unwrap_or("").as_bytes();
            put_varint(&mut out, name.len() as u64);
            out.extend_from_slice(name);
        }
    }
    out
}

/// One saved version, read back into memory for a comparison. Entries keep the order of the
/// scan: the parent of an entry always comes before it and the children of a folder are next to
/// each other.
#[derive(Debug)]
pub struct Snapshot {
    parent: Vec<NodeId>,
    kind: Vec<NodeKind>,
    status: Vec<NodeStatus>,
    size: Vec<u64>,
    name_start: Vec<u32>,
    names: String,
    first_child: Vec<NodeId>,
    child_count: Vec<u32>,
}

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.data.get(self.at)?;
        self.at += 1;
        Some(b)
    }
    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let s = self.data.get(self.at..end)?;
        self.at = end;
        Some(s)
    }
}

impl Snapshot {
    /// Reads a whole file. `None` when anything is wrong: header, length, checksum or records.
    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut head = bytes;
        let (h, header_len) = Header::read(&mut head)?;
        let body_end = usize::try_from(header_len.checked_add(h.body_len)?).ok()?;
        if bytes.len() != body_end.checked_add(8)? {
            return None;
        }
        let body = &bytes[header_len as usize..body_end];
        let sum = u64::from_le_bytes(bytes[body_end..].try_into().ok()?);
        if fnv(body) != sum {
            return None;
        }
        let n = usize::try_from(h.entries).ok()?;
        if n == 0 || n as u64 > u64::from(u32::MAX) || n > body.len() {
            return None;
        }
        let mut s = Self {
            parent: Vec::with_capacity(n),
            kind: Vec::with_capacity(n),
            status: Vec::with_capacity(n),
            size: Vec::with_capacity(n),
            name_start: Vec::with_capacity(n + 1),
            names: String::new(),
            first_child: vec![0; n],
            child_count: vec![0; n],
        };
        let mut c = Cursor { data: body, at: 0 };
        for i in 0..n {
            let parent = if i == 0 {
                0
            } else {
                let d = u32::try_from(c.varint()?).ok()?;
                if d == 0 || d as usize > i {
                    return None;
                }
                i as u32 - d
            };
            let flags = c.byte()?;
            let kind = match flags & 3 {
                0 => NodeKind::Folder,
                1 => NodeKind::File,
                2 => NodeKind::Link,
                _ => return None,
            };
            let status = match flags >> 2 {
                0 => NodeStatus::Normal,
                1 => NodeStatus::SkippedProtected,
                2 => NodeStatus::SkippedCloud,
                3 => NodeStatus::SkippedLoop,
                4 => NodeStatus::NoAccess,
                _ => return None,
            };
            let size = c.varint()?;
            s.name_start.push(u32::try_from(s.names.len()).ok()?);
            if i > 0 {
                let len = usize::try_from(c.varint()?).ok()?;
                s.names.push_str(std::str::from_utf8(c.take(len)?).ok()?);
                // Children must follow each other and belong to a folder.
                let p = parent as usize;
                if s.kind[p] != NodeKind::Folder {
                    return None;
                }
                if s.child_count[p] == 0 {
                    s.first_child[p] = i as u32;
                } else if s.first_child[p] + s.child_count[p] != i as u32 {
                    return None;
                }
                s.child_count[p] += 1;
            } else if kind != NodeKind::Folder {
                return None;
            }
            s.parent.push(parent);
            s.kind.push(kind);
            s.status.push(status);
            s.size.push(size);
        }
        s.name_start.push(u32::try_from(s.names.len()).ok()?);
        (c.at == body.len()).then_some(s)
    }

    /// Number of entries, the scanned folder included.
    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_empty()
    }

    pub(crate) fn name(&self, id: NodeId) -> &str {
        let i = id as usize;
        &self.names[self.name_start[i] as usize..self.name_start[i + 1] as usize]
    }

    pub(crate) fn kind(&self, id: NodeId) -> NodeKind {
        self.kind[id as usize]
    }

    pub(crate) fn status(&self, id: NodeId) -> NodeStatus {
        self.status[id as usize]
    }

    pub(crate) fn size(&self, id: NodeId) -> u64 {
        self.size[id as usize]
    }

    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        (id > 0).then(|| self.parent[id as usize])
    }

    pub(crate) fn children(&self, id: NodeId) -> Range<NodeId> {
        let i = id as usize;
        if self.child_count[i] == 0 {
            return 0..0;
        }
        self.first_child[i]..self.first_child[i] + self.child_count[i]
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::contract::{PartialReason, ScanMode};
    use crate::core::tree::{FinishInfo, NewEntry};
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicU32, Ordering};

    pub(crate) struct Scratch(pub PathBuf);
    impl Scratch {
        pub fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "folder-lookup-h-{}-{}-{tag}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn os(s: &str) -> OsString {
        OsString::from(s)
    }

    /// A finished tree. `files` are `(folder, name, size)` with the folder `""` for the root or
    /// one name; the folders are made as needed.
    pub(crate) fn tree_of(
        root: &str,
        kind: ScanKind,
        state: ResultState,
        files: &[(&str, &str, u64)],
    ) -> ScanTree {
        let mut t = ScanTree::new(
            PathBuf::from(root),
            kind,
            ScanMode::Performance,
            false,
            None,
            16,
        );
        let mut folders: Vec<&str> = files
            .iter()
            .map(|f| f.0)
            .filter(|f| !f.is_empty())
            .collect();
        folders.sort_unstable();
        folders.dedup();
        let names: Vec<OsString> = folders.iter().map(|f| os(f)).collect();
        let mut top: Vec<NewEntry<'_>> = names.iter().map(|n| NewEntry::folder(n, None)).collect();
        let root_files: Vec<OsString> = files
            .iter()
            .filter(|f| f.0.is_empty())
            .map(|f| os(f.1))
            .collect();
        let root_sizes: Vec<u64> = files
            .iter()
            .filter(|f| f.0.is_empty())
            .map(|f| f.2)
            .collect();
        for (n, s) in root_files.iter().zip(&root_sizes) {
            top.push(NewEntry::file(n, *s, *s, None));
        }
        let range = t.add_children(0, &top).unwrap();
        for (i, folder) in folders.iter().enumerate() {
            let inside: Vec<(OsString, u64)> = files
                .iter()
                .filter(|f| f.0 == *folder)
                .map(|f| (os(f.1), f.2))
                .collect();
            let entries: Vec<NewEntry<'_>> = inside
                .iter()
                .map(|(n, s)| NewEntry::file(n, *s, *s, None))
                .collect();
            t.add_children(range.start + i as u32, &entries).unwrap();
        }
        t.finish(FinishInfo {
            state,
            elapsed: Duration::from_secs(1),
            taken_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        });
        t
    }

    pub(crate) fn full(root: &str, files: &[(&str, &str, u64)]) -> ScanTree {
        tree_of(root, ScanKind::Full, ResultState::Complete, files)
    }

    fn store(s: &Scratch) -> HistoryStore {
        HistoryStore::new(s.0.join("history"), true)
    }

    fn files_in(store: &HistoryStore) -> usize {
        fs::read_dir(store.dir()).map_or(0, |d| d.count())
    }

    #[test]
    fn a_complete_full_scan_round_trips_through_the_file() {
        let s = Scratch::new("rt");
        let st = store(&s);
        let t = full(r"C:\Data", &[("docs", "a.txt", 10), ("", "b.bin", 5)]);
        let v = st.save(&t).unwrap().expect("saved");
        assert_eq!((v.id, v.total_size, v.item_count), (1, 15, 3));
        let listed = st.versions(Path::new(r"C:\Data")).unwrap();
        assert_eq!(listed, vec![v.clone()]);
        let snap = st.load(Path::new(r"C:\Data"), 1).unwrap();
        assert_eq!(snap.len(), t.len());
        for id in 0..t.len() as NodeId {
            assert_eq!(snap.size(id), t.size(id).unwrap());
            assert_eq!(snap.kind(id), t.kind(id).unwrap());
            assert_eq!(snap.parent(id), t.parent(id));
            if id > 0 {
                assert_eq!(snap.name(id), t.name(id).unwrap());
            }
        }
    }

    #[test]
    fn quick_and_partial_scans_are_not_saved() {
        let s = Scratch::new("nosave");
        let st = store(&s);
        let quick = tree_of(
            r"C:\Data",
            ScanKind::Quick,
            ResultState::Complete,
            &[("", "a", 1)],
        );
        assert_eq!(st.save(&quick).unwrap(), None);
        for reason in [
            PartialReason::Cancelled,
            PartialReason::NormalModeLimit,
            PartialReason::MemoryLimit,
            PartialReason::Disconnected,
        ] {
            let t = tree_of(
                r"C:\Data",
                ScanKind::Full,
                ResultState::Partial(reason),
                &[("", "a", 1)],
            );
            assert_eq!(st.save(&t).unwrap(), None, "{reason:?}");
        }
        assert_eq!(files_in(&st), 0, "nothing was written, not even the folder");
        assert!(st.versions(Path::new(r"C:\Data")).unwrap().is_empty());
    }

    #[test]
    fn a_fourth_version_replaces_the_oldest() {
        let s = Scratch::new("four");
        let st = store(&s);
        for n in 1..=4u64 {
            let t = full(r"C:\Data", &[("", "a", n * 100)]);
            assert_eq!(st.save(&t).unwrap().unwrap().id, n);
        }
        let v = st.versions(Path::new(r"C:\Data")).unwrap();
        assert_eq!(
            v.iter().map(|v| v.id).collect::<Vec<_>>(),
            [4, 3, 2],
            "newest first"
        );
        assert_eq!(files_in(&st), 3, "the file of version 1 is gone");
        assert!(matches!(
            st.load(Path::new(r"C:\Data"), 1),
            Err(CoreError::UnknownVersion(1))
        ));
    }

    #[test]
    fn paths_have_their_own_versions_and_the_case_rule_applies() {
        let s = Scratch::new("paths");
        let st = store(&s);
        st.save(&full(r"C:\One", &[("", "a", 1)])).unwrap();
        st.save(&full(r"C:\Two", &[("", "a", 2)])).unwrap();
        st.save(&full(r"c:\one\", &[("", "a", 3)])).unwrap();
        assert_eq!(st.versions(Path::new(r"C:\One")).unwrap().len(), 2);
        assert_eq!(st.versions(Path::new(r"C:\Two")).unwrap().len(), 1);
        assert!(st.versions(Path::new(r"C:\Three")).unwrap().is_empty());
        // Case-sensitive file systems keep them apart.
        let cs = HistoryStore::new(st.dir().to_path_buf(), false);
        assert!(cs.versions(Path::new(r"C:\ONE")).unwrap().is_empty());
    }

    #[test]
    fn damaged_files_are_skipped_not_fatal() {
        let s = Scratch::new("damage");
        let st = store(&s);
        for n in 1..=3u64 {
            st.save(&full(r"C:\Data", &[("", "a", n)])).unwrap();
        }
        let key = st.key_of(Path::new(r"C:\Data"));
        // Version 3: cut short (header says more). Version 2: a flipped byte in the body.
        let p3 = st.file_path(&key, 3);
        let bytes = fs::read(&p3).unwrap();
        fs::write(&p3, &bytes[..bytes.len() - 5]).unwrap();
        let p2 = st.file_path(&key, 2);
        let mut bytes = fs::read(&p2).unwrap();
        let at = bytes.len() - 10;
        bytes[at] ^= 0xff;
        fs::write(&p2, &bytes).unwrap();
        // Stray and empty files in the folder change nothing.
        fs::write(st.dir().join("junk.flh"), b"").unwrap();
        fs::write(st.file_path(&key, 9), b"not a history file").unwrap();
        fs::write(st.file_path(&key, 8), b"").unwrap();

        let v = st.versions(Path::new(r"C:\Data")).unwrap();
        assert_eq!(
            v.iter().map(|v| v.id).collect::<Vec<_>>(),
            [2, 1],
            "truncated and junk files are not listed; a flipped body byte shows only on load"
        );
        assert!(matches!(
            st.load(Path::new(r"C:\Data"), 2),
            Err(CoreError::Io(_))
        ));
        assert!(st.load(Path::new(r"C:\Data"), 1).is_ok());
        // A new save still works and gets a number above every file, damaged or not.
        let nv = st
            .save(&full(r"C:\Data", &[("", "a", 7)]))
            .unwrap()
            .unwrap();
        assert_eq!(nv.id, 10);
    }

    #[test]
    fn a_damaged_header_or_body_never_panics() {
        let s = Scratch::new("fuzz");
        let st = store(&s);
        st.save(&full(r"C:\Data", &[("a", "x", 5), ("", "y", 6)]))
            .unwrap();
        let key = st.key_of(Path::new(r"C:\Data"));
        let good = fs::read(st.file_path(&key, 1)).unwrap();
        assert!(Snapshot::decode(&good).is_some());
        for at in 0..good.len() {
            let mut b = good.clone();
            b[at] ^= 0x55;
            assert!(Snapshot::decode(&b).is_none(), "byte {at}");
        }
        for len in 0..good.len() {
            assert!(Snapshot::decode(&good[..len]).is_none(), "length {len}");
        }
    }

    #[test]
    fn the_compare_needs_two_valid_versions() {
        let s = Scratch::new("need2");
        let st = store(&s);
        let req = |older, newer| CompareRequest {
            path: PathBuf::from(r"C:\Data"),
            older,
            newer,
        };
        assert_eq!(
            st.compare(&req(1, 2)).unwrap_err(),
            CoreError::NeedTwoVersions
        );
        st.save(&full(r"C:\Data", &[("", "a", 1)])).unwrap();
        assert_eq!(
            st.compare(&req(1, 1)).unwrap_err(),
            CoreError::NeedTwoVersions
        );
        assert_eq!(
            st.compare(&req(1, 2)).unwrap_err(),
            CoreError::NeedTwoVersions
        );
        st.save(&full(r"C:\Data", &[("", "a", 2)])).unwrap();
        assert_eq!(
            st.compare(&req(1, 5)).unwrap_err(),
            CoreError::UnknownVersion(5)
        );
        assert!(st.compare(&req(1, 2)).is_ok());
    }

    #[test]
    fn nothing_but_the_history_folder_is_written() {
        let s = Scratch::new("onlyhist");
        let scanned = s.0.join("scanned");
        fs::create_dir_all(&scanned).unwrap();
        fs::write(scanned.join("f.txt"), b"abc").unwrap();
        let st = store(&s);
        st.save(&full(scanned.to_str().unwrap(), &[("", "f.txt", 3)]))
            .unwrap();
        let names: Vec<_> = fs::read_dir(&scanned)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [OsString::from("f.txt")]);
        assert_eq!(fs::read(scanned.join("f.txt")).unwrap(), b"abc");
        assert!(fs::read_dir(st.dir()).unwrap().all(|e| e
            .unwrap()
            .path()
            .extension()
            .is_some_and(|x| x == EXTENSION)));
    }
}
