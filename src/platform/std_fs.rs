//! Portable directory reader built on `std::fs` (task B5).
//!
//! macOS and Linux use it as their only reader. Windows uses it in tests, to cross-check the
//! native reader, and for a folder on a file system that the native listing call refuses.
//!
//! Differences from the native Windows reader:
//! * Allocated size is `blocks * 512` on Unix. Where the platform gives no block count it is the
//!   logical size rounded up to 4096 (an estimate).
//! * File identity (device and inode) is reported for folders, and for files only when they have
//!   more than one name, so the scanner keeps a small candidate list.
//!
//! Nothing here opens a file for reading: it asks the directory for names and metadata only.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{DirReader, FileIdentity, RawEntry, RawKind};

/// The `std::fs` implementation of [`DirReader`].
#[derive(Debug, Clone, Copy, Default)]
pub struct StdReader;

impl DirReader for StdReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> io::Result<()> {
        for entry in fs::read_dir(path)? {
            // An entry that vanished while the folder was listed is ignored (AC-3.3).
            let Ok(entry) = entry else { continue };
            let Ok(meta) = entry.metadata() else { continue };
            out.push(raw_entry(entry.file_name(), &meta));
        }
        Ok(())
    }

    fn dir_identity(&self, path: &Path) -> Option<FileIdentity> {
        let meta = fs::metadata(path).ok()?;
        identity_of(&meta, true)
    }

    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        let meta = fs::symlink_metadata(path).ok()?;
        Some((meta.len(), allocated_of(&meta)))
    }

    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        fs::read_link(path).ok()
    }
}

/// Builds one entry from directory metadata (`lstat`: links are not followed).
pub(super) fn raw_entry(name: std::ffi::OsString, meta: &fs::Metadata) -> RawEntry {
    let ft = meta.file_type();
    let kind = if ft.is_symlink() || is_other_reparse(meta) {
        RawKind::Link
    } else if ft.is_dir() {
        RawKind::Folder
    } else {
        RawKind::File
    };
    let (size, allocated) = match kind {
        RawKind::File => (meta.len(), allocated_of(meta)),
        _ => (0, 0),
    };
    RawEntry {
        name,
        kind,
        size,
        allocated,
        modified: modified_secs(meta),
        identity: identity_of(meta, kind == RawKind::Folder),
        cloud: false,
    }
}

fn modified_secs(meta: &fs::Metadata) -> Option<i64> {
    let t = meta.modified().ok()?;
    Some(match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    })
}

/// A junction or other reparse point that `std` does not call a symlink (Windows only).
#[cfg(windows)]
fn is_other_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_other_reparse(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn allocated_of(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
fn allocated_of(meta: &fs::Metadata) -> u64 {
    meta.len().div_ceil(4096) * 4096
}

#[cfg(unix)]
fn identity_of(meta: &fs::Metadata, always: bool) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    // Inode 0 is no identity (some file systems report it for every entry, I1).
    (meta.ino() != 0 && (always || meta.nlink() > 1)).then(|| FileIdentity {
        volume: meta.dev(),
        index: u128::from(meta.ino()),
    })
}

#[cfg(not(unix))]
fn identity_of(_meta: &fs::Metadata, _always: bool) -> Option<FileIdentity> {
    None
}
