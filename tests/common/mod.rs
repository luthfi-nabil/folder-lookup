//! Helpers shared by the acceptance tests (T2). Test trees are made below the system temp
//! folder (outside the repository) and removed again when the test ends.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use folder_lookup::core::contract::*;
use folder_lookup::core::modes::Limits;
use folder_lookup::core::queue::RealScanService;
use folder_lookup::platform::{self, DirReader, FileIdentity, RawEntry, RawKind};

/// A scratch folder that is deleted at the end (links and the no-access rule are undone first).
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fl-accept-{}-{}-{tag}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    pub fn path(&self, rel: &str) -> PathBuf {
        let mut p = self.0.clone();
        for part in rel.split('/').filter(|s| !s.is_empty()) {
            p.push(part);
        }
        p
    }
    pub fn dir(&self, rel: &str) -> PathBuf {
        let p = self.path(rel);
        fs::create_dir_all(&p).unwrap();
        p
    }
    /// A file of `bytes` bytes (content is a repeating pattern, so hashes differ per file).
    pub fn file(&self, rel: &str, bytes: usize) -> PathBuf {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let seed = rel
            .bytes()
            .fold(7u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
        let data: Vec<u8> = (0..bytes).map(|i| seed.wrapping_add(i as u8)).collect();
        fs::write(&p, data).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // Undo a deny rule made by a test, and remove junctions before the recursive delete.
            let na = self.0.join("noaccess");
            if na.exists() {
                let _ = std::process::Command::new("icacls")
                    .arg(&na)
                    .arg("/reset")
                    .output();
            }
            for l in LINKS.lock().unwrap().drain(..) {
                if l.starts_with(&self.0) {
                    let _ = fs::remove_dir(&l);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

static LINKS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Makes a directory link (junction on Windows, symlink elsewhere). `false` if not possible.
pub fn make_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    {
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            LINKS.lock().unwrap().push(link.to_path_buf());
        }
        ok
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

/// The reader of this platform as an owned value.
pub struct PlatformReader;

impl DirReader for PlatformReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        platform::reader().list_dir(path, out)
    }
    fn dir_identity(&self, path: &Path) -> Option<FileIdentity> {
        platform::reader().dir_identity(path)
    }
    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        platform::reader().file_sizes(path)
    }
    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        platform::reader().link_target(path)
    }
    fn is_available(&self, path: &Path) -> bool {
        platform::reader().is_available(path)
    }
}

pub fn service_with(
    reader: Arc<dyn DirReader>,
    extra_protected: Vec<PathBuf>,
    limits: Limits,
    kind: DriveKind,
) -> RealScanService {
    RealScanService::with_parts(
        reader,
        extra_protected,
        cfg!(windows),
        limits,
        Box::new(move |_| kind),
    )
}

pub fn service() -> RealScanService {
    service_with(
        Arc::new(PlatformReader),
        Vec::new(),
        Limits::default(),
        DriveKind::Ssd,
    )
}

pub fn request(starts: Vec<PathBuf>, kind: ScanKind, mode: ScanMode) -> ScanRequest {
    ScanRequest {
        starts,
        options: ScanOptions::new(kind, mode),
    }
}

pub fn collect(h: &ScanHandle) -> Vec<ScanEvent> {
    let mut out = Vec::new();
    while let Ok(e) = h.events.recv_timeout(Duration::from_secs(120)) {
        let last = matches!(e, ScanEvent::Finished { .. });
        out.push(e);
        if last {
            break;
        }
    }
    out
}

pub fn results(ev: &[ScanEvent]) -> Vec<ScanResult> {
    ev.iter()
        .filter_map(|e| match e {
            ScanEvent::ItemFinished { result, .. } => Some(result.clone()),
            _ => None,
        })
        .collect()
}

pub fn failures(ev: &[ScanEvent]) -> Vec<CoreError> {
    ev.iter()
        .filter_map(|e| match e {
            ScanEvent::ItemFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .collect()
}

/// Scans one folder with the real platform reader and returns its single result.
pub fn scan(path: &Path, opts: ScanOptions) -> ScanResult {
    let ev = collect(
        &service()
            .start(ScanRequest {
                starts: vec![path.to_path_buf()],
                options: opts,
            })
            .unwrap(),
    );
    let mut r = results(&ev);
    assert_eq!(r.len(), 1, "one result expected, events: {}", ev.len());
    r.remove(0)
}

pub fn full(path: &Path) -> ScanResult {
    scan(
        path,
        ScanOptions::new(ScanKind::Full, ScanMode::Performance),
    )
}

/// Finds entries by exact name through a flat search (any depth).
pub fn find(src: &Arc<dyn ResultsSource>, name: &str) -> Vec<NodeInfo> {
    let mut q = QueryRequest::new(src.summary().root);
    q.search = name.to_string();
    let view = src.query(&q, &CancelFlag::new()).unwrap();
    src.rows(&view, 0..view.len())
        .into_iter()
        .map(|r| r.info)
        .filter(|i| i.name == name)
        .collect()
}

pub fn find_one(src: &Arc<dyn ResultsSource>, name: &str) -> NodeInfo {
    let mut v = find(src, name);
    assert_eq!(
        v.len(),
        1,
        "expected exactly one entry named {name:?}, got {}",
        v.len()
    );
    v.remove(0)
}

/// FNV-1a hash of everything about a tree: relative path, size, modified time and the CONTENT
/// of every file. Links are not followed. Used by the read-only proof (AC-8.2, AC-9.6).
pub fn hash_tree(root: &Path) -> (u64, usize) {
    fn mix(h: &mut u64, bytes: &[u8]) {
        for b in bytes {
            *h ^= u64::from(*b);
            *h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    fn walk(dir: &Path, root: &Path, h: &mut u64, n: &mut usize) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let meta = fs::symlink_metadata(e.path()).unwrap();
            let rel = e
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            mix(h, rel.as_bytes());
            mix(h, &meta.len().to_le_bytes());
            if let Ok(m) = meta.modified() {
                let t = m
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                mix(h, &t.to_le_bytes());
            }
            *n += 1;
            if meta.is_dir() && !meta.file_type().is_symlink() && !is_reparse(&meta) {
                walk(&e.path(), root, h, n);
            } else if meta.is_file() {
                mix(h, &fs::read(e.path()).unwrap());
            }
        }
    }
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut n = 0;
    walk(root, root, &mut h, &mut n);
    (h, n)
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// A virtual file system: no disk is read. A start folder holds `folders` subfolders named
/// `d0..`, each with `files` files named `f0..` of `size` bytes. Used for the 200,000 and
/// 500,000 limits and the 100,000-files-in-one-folder case, which would take minutes to write.
pub struct VirtualReader {
    pub bases: Vec<PathBuf>,
    pub folders: usize,
    pub files: usize,
    pub size: u64,
}

impl DirReader for VirtualReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        let mk = |name: String, kind: RawKind, size: u64, id: u128| RawEntry {
            name: name.into(),
            kind,
            size,
            allocated: if size == 0 {
                0
            } else {
                size.div_ceil(4096) * 4096
            },
            modified: Some(1_700_000_000),
            identity: (kind == RawKind::Folder).then_some(FileIdentity {
                volume: 1,
                index: id,
            }),
            cloud: false,
        };
        let Some(base) = self.bases.iter().find(|b| path.starts_with(b)) else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        let rel: Vec<_> = path.strip_prefix(base).unwrap().components().collect();
        match rel.len() {
            0 => {
                for i in 0..self.folders {
                    out.push(mk(format!("d{i}"), RawKind::Folder, 0, 1000 + i as u128));
                }
                if self.folders == 0 {
                    for j in 0..self.files {
                        out.push(mk(format!("f{j}"), RawKind::File, self.size, 0));
                    }
                }
            }
            1 => {
                for j in 0..self.files {
                    out.push(mk(format!("f{j}"), RawKind::File, self.size, 0));
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn dir_identity(&self, _path: &Path) -> Option<FileIdentity> {
        Some(FileIdentity {
            volume: 1,
            index: 1,
        })
    }
    fn file_sizes(&self, _path: &Path) -> Option<(u64, u64)> {
        None
    }
    fn link_target(&self, _path: &Path) -> Option<PathBuf> {
        None
    }
}

/// The same text with everything inside comments, strings and characters blanked (line ends
/// kept), so that a brace or an attribute written there is not taken for code.
fn blanked(src: &str) -> Vec<u8> {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        // `r"..."`, `r#"..."#` and their byte forms.
        let raw = (rest[0] == b'r'
            && (i == 0 || !ident(b[i - 1]) || (b[i - 1] == b'b' && (i < 2 || !ident(b[i - 2])))))
        .then(|| rest[1..].iter().take_while(|c| **c == b'#').count())
        .filter(|n| rest.get(1 + n) == Some(&b'"'));
        let end = if rest.starts_with(b"//") {
            i + rest.iter().position(|c| *c == b'\n').unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            let (mut depth, mut j) = (1, i + 2);
            while depth > 0 && j < b.len() {
                if b[j..].starts_with(b"/*") {
                    (depth, j) = (depth + 1, j + 2);
                } else if b[j..].starts_with(b"*/") {
                    (depth, j) = (depth - 1, j + 2);
                } else {
                    j += 1;
                }
            }
            j
        } else if let Some(hashes) = raw {
            let close = format!("\"{}", "#".repeat(hashes));
            let from = i + 2 + hashes;
            from + src[from..].find(&close).expect("raw string ends") + close.len()
        } else if rest[0] == b'"' {
            let mut j = i + 1;
            while b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            j + 1
        } else if rest[0] == b'\'' && rest.get(1) == Some(&b'\\') {
            i + 3
                + rest[3..]
                    .iter()
                    .position(|c| *c == b'\'')
                    .expect("char ends")
                + 1
        } else if rest[0] == b'\'' {
            // One character and a quote is a literal; anything else is a lifetime.
            match src[i + 1..].chars().next() {
                Some(c) if b.get(i + 1 + c.len_utf8()) == Some(&b'\'') => i + 2 + c.len_utf8(),
                _ => {
                    i += 1;
                    continue;
                }
            }
        } else {
            i += 1;
            continue;
        };
        for c in &mut out[i..end] {
            if *c != b'\n' && *c != b'\r' {
                *c = b' ';
            }
        }
        i = end;
    }
    out
}

/// A source file without its test-only items. Only the item under each `#[cfg(test)]` (or
/// `#[cfg(all(test, ..))]`) is removed: product code written after it stays. The item must end
/// in `;` or a `{}` block; any other shape panics, so nothing is hidden by a wrong guess.
pub fn product_code(src: &str) -> String {
    let mask = blanked(src);
    let find = |from: usize, what: &[u8]| {
        mask[from..]
            .windows(what.len())
            .position(|w| w == what)
            .map(|at| from + at)
    };
    let next_test_item = |from: usize| {
        [&b"#[cfg(test)]"[..], b"#[cfg(all(test"]
            .iter()
            .filter_map(|m| find(from, m))
            .min()
    };
    let mut out = String::new();
    let mut kept = 0;
    while let Some(start) = next_test_item(kept) {
        let (mut nest, mut braces, mut i) = (0i32, 0i32, start);
        loop {
            let c = *mask
                .get(i)
                .unwrap_or_else(|| panic!("test item at byte {start} does not end"));
            i += 1;
            match c {
                b'(' | b'[' => nest += 1,
                b')' | b']' => nest -= 1,
                b'{' => braces += 1,
                b'}' => {
                    braces -= 1;
                    assert!(braces >= 0, "unsupported test item at byte {start}");
                    if braces == 0 && nest == 0 {
                        break;
                    }
                }
                b';' if braces == 0 && nest == 0 => break,
                _ => {}
            }
        }
        out.push_str(&src[kept..start]);
        kept = i;
    }
    out.push_str(&src[kept..]);
    out
}
