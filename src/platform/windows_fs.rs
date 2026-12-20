//! Native Windows directory reader (task B5).
//!
//! One handle and a few `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` calls per
//! folder return, for every entry: name, size, allocated size, times, attributes, reparse tag and
//! a 128-bit file id. Measured in B2 at about 190,000 files per second on a real drive. Opening
//! every file instead would be about 13 times slower, so no file is ever opened for listing.
//!
//! The reader never opens a file for reading. Handles are opened with list-directory or
//! read-attributes access only, share mode "all", and are closed before the call returns.
//! Paths are turned into the extended-length form (`\\?\`) here and nowhere else (AC-6.4).

use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FileIdInfo,
    FileStandardInfo, GetFileInformationByHandleEx, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_EXTD_DIR_INFO, FILE_ID_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_STANDARD_INFO, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::std_fs::StdReader;
use super::{DirReader, FileIdentity, RawEntry, RawKind};

const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_NOT_SUPPORTED: i32 = 50;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_INVALID_FUNCTION: i32 = 1;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Offline, recall on open, recall on data access: the cloud placeholder bits (AC-5.5).
const CLOUD_ATTRIBUTES: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
const TAG_MOUNT_POINT: u32 = 0xA000_0003;
const TAG_SYMLINK: u32 = 0xA000_000C;
/// Cloud file tags are `0x9000_001A` with the middle bits holding the provider state.
const TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;
const TAG_CLOUD: u32 = 0x9000_001A;

/// Size of the listing buffer: enough for a few thousand entries per call.
const BUFFER_BYTES: usize = 256 * 1024;

thread_local! {
    /// One listing buffer per scan thread, allocated once. `u64` keeps it 8-byte aligned.
    static BUFFER: RefCell<Vec<u64>> = RefCell::new(vec![0u64; BUFFER_BYTES / 8]);
}

/// The native Windows implementation of [`DirReader`].
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsReader;

impl DirReader for WindowsReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> io::Result<()> {
        let wide = wide_extended(path);
        let handle = open(&wide, FILE_LIST_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS)?;
        let before = out.len();
        let result = BUFFER.with(|b| list_into(handle, &mut b.borrow_mut(), out));
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        match result {
            // A file system that refuses the extended listing (for example FAT): use `std`.
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER | ERROR_INVALID_FUNCTION)
                ) =>
            {
                out.truncate(before);
                StdReader.list_dir(path, out)
            }
            other => other,
        }
    }

    fn dir_identity(&self, path: &Path) -> Option<FileIdentity> {
        let wide = wide_extended(path);
        let handle = open(&wide, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
        // SAFETY: `info` is a plain struct of integers; zero is a valid starting value.
        let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid for the size given and the handle is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        let index = u128::from_le_bytes(info.FileId.Identifier);
        usable_id(index).then_some(FileIdentity { volume: 0, index })
    }

    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        let wide = wide_extended(path);
        let handle = open(
            &wide,
            FILE_READ_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .ok()?;
        // SAFETY: `info` is a plain struct of integers; zero is a valid starting value.
        let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid for the size given and the handle is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        };
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        (ok != 0).then(|| {
            (
                info.EndOfFile.max(0) as u64,
                info.AllocationSize.max(0) as u64,
            )
        })
    }

    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        let wide = wide_extended(path);
        let handle = open(
            &wide,
            FILE_READ_ATTRIBUTES,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .ok()?;
        let mut buf = vec![0u8; 16 * 1024];
        let mut returned = 0u32;
        // SAFETY: `buf` is valid for its length; the handle is open; no input buffer is used.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_GET_REPARSE_POINT,
                std::ptr::null(),
                0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        parse_reparse_target(&buf[..returned as usize])
    }

    fn set_background_priority(&self, on: bool) {
        let mode = if on {
            THREAD_MODE_BACKGROUND_BEGIN
        } else {
            THREAD_MODE_BACKGROUND_END
        };
        // SAFETY: the pseudo handle of the calling thread is always valid. Failure (for example
        // asking to end a mode that was never begun) only means the priority stays as it was.
        unsafe { SetThreadPriority(GetCurrentThread(), mode) };
    }
}

/// True for the cloud placeholder attribute bits (AC-5.5).
pub fn has_cloud_attributes(attributes: u32) -> bool {
    attributes & CLOUD_ATTRIBUTES != 0
}

fn open(wide_path: &[u16], access: u32, flags: u32) -> io::Result<HANDLE> {
    // SAFETY: `wide_path` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(handle)
    }
}

/// Reads every entry of the open folder into `out`.
fn list_into(handle: HANDLE, buffer: &mut [u64], out: &mut Vec<RawEntry>) -> io::Result<()> {
    let bytes = std::mem::size_of_val(buffer) as u32;
    let base = buffer.as_mut_ptr().cast::<u8>();
    let mut class = FileIdExtdDirectoryRestartInfo;
    loop {
        // SAFETY: `base` points to `bytes` writable bytes, aligned to 8; the handle is open.
        let ok = unsafe { GetFileInformationByHandleEx(handle, class, base.cast(), bytes) };
        if ok == 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                Ok(())
            } else {
                Err(e)
            };
        }
        class = FileIdExtdDirectoryInfo;
        let mut offset = 0usize;
        loop {
            // SAFETY: the system filled the buffer with a chain of `FILE_ID_EXTD_DIR_INFO`
            // records, each starting at an 8-byte aligned offset, ending with `NextEntryOffset`
            // 0. `offset` always points at the start of a record inside the filled buffer.
            let rec = unsafe { &*(base.add(offset) as *const FILE_ID_EXTD_DIR_INFO) };
            push_entry(rec, out);
            if rec.NextEntryOffset == 0 {
                break;
            }
            offset += rec.NextEntryOffset as usize;
        }
    }
}

fn push_entry(rec: &FILE_ID_EXTD_DIR_INFO, out: &mut Vec<RawEntry>) {
    let len = rec.FileNameLength as usize / 2;
    // SAFETY: the name follows the fixed part of the record and holds `FileNameLength` bytes
    // inside the buffer filled by the system.
    let name_units =
        unsafe { std::slice::from_raw_parts(std::ptr::addr_of!(rec.FileName).cast::<u16>(), len) };
    if name_units == [b'.' as u16] || name_units == [b'.' as u16, b'.' as u16] {
        return;
    }
    let attrs = rec.FileAttributes;
    let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
    let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let tag = rec.ReparsePointTag;
    let cloud_tag = reparse && (tag & TAG_CLOUD_MASK) == TAG_CLOUD;
    let cloud = cloud_tag || has_cloud_attributes(attrs);
    // A cloud placeholder is a file or folder, not a link. Symlinks and junctions are links.
    // Any other reparse point on a folder is never entered; on a file (compressed, deduplicated)
    // it is an ordinary file.
    let is_link = reparse
        && !cloud_tag
        && (tag == TAG_SYMLINK || tag == TAG_MOUNT_POINT || (is_dir && tag != 0));
    let kind = if is_link {
        RawKind::Link
    } else if is_dir {
        RawKind::Folder
    } else {
        RawKind::File
    };
    let (size, allocated) = if kind == RawKind::File {
        (
            rec.EndOfFile.max(0) as u64,
            rec.AllocationSize.max(0) as u64,
        )
    } else {
        (0, 0)
    };
    out.push(RawEntry {
        name: OsString::from_wide(name_units),
        kind,
        size,
        allocated,
        modified: filetime_to_unix(rec.LastWriteTime),
        identity: if kind == RawKind::Link {
            None
        } else {
            let index = u128::from_le_bytes(rec.FileId.Identifier);
            usable_id(index).then_some(FileIdentity { volume: 0, index })
        },
        cloud,
    });
}

/// A file id that can tell files apart. Some file systems and servers report 0 or all ones for
/// every entry; such an id is no identity (it would make every file one hard link) (I1).
fn usable_id(index: u128) -> bool {
    index != 0 && index != u128::MAX && index != u128::from(u64::MAX)
}

impl WindowsReader {
    /// Identity of what `path` points to (links are followed), with the volume serial number,
    /// so two paths on different volumes never compare equal. `None` when the file system
    /// gives no usable id.
    pub fn full_identity(&self, path: &Path) -> Option<FileIdentity> {
        let wide = wide_extended(path);
        let handle = open(&wide, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
        // SAFETY: `info` is a plain struct of integers; zero is a valid starting value.
        let mut info: FILE_ID_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid for the size given and the handle is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileIdInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        let index = u128::from_le_bytes(info.FileId.Identifier);
        usable_id(index).then_some(FileIdentity {
            volume: info.VolumeSerialNumber,
            index,
        })
    }

    /// Number of names (hard links) of the file `path` points to.
    pub fn link_count(&self, path: &Path) -> Option<u32> {
        let wide = wide_extended(path);
        let handle = open(&wide, FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
        // SAFETY: `info` is a plain struct of integers; zero is a valid starting value.
        let mut info: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is valid for the size given and the handle is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStandardInfo,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
            )
        };
        // SAFETY: the handle came from `CreateFileW` and is closed exactly once.
        unsafe { CloseHandle(handle) };
        (ok != 0).then_some(info.NumberOfLinks)
    }
}

/// FILETIME (100 ns ticks since 1601) to UTC seconds since 1970. 0 means "not set".
fn filetime_to_unix(t: i64) -> Option<i64> {
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    (t > 0).then(|| t / 10_000_000 - EPOCH_DIFF_SECS)
}

/// Reads the target out of a `REPARSE_DATA_BUFFER` of a symlink or a junction.
fn parse_reparse_target(buf: &[u8]) -> Option<PathBuf> {
    let u16_at = |at: usize| -> Option<usize> {
        let b = buf.get(at..at + 2)?;
        Some(usize::from(u16::from_le_bytes([b[0], b[1]])))
    };
    let tag = u32::from_le_bytes(buf.get(0..4)?.try_into().ok()?);
    // Header is 8 bytes; the name offsets follow, then (symlink only) 4 bytes of flags.
    let path_buffer = match tag {
        TAG_SYMLINK => 8 + 8 + 4,
        TAG_MOUNT_POINT => 8 + 8,
        _ => return None,
    };
    let (sub_off, sub_len) = (u16_at(8)?, u16_at(10)?);
    let (print_off, print_len) = (u16_at(12)?, u16_at(14)?);
    let read = |off: usize, len: usize| -> Option<String> {
        let bytes = buf.get(path_buffer + off..path_buffer + off + len)?;
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Some(String::from_utf16_lossy(&units))
    };
    let text = read(print_off, print_len)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let s = read(sub_off, sub_len)?;
            Some(s.strip_prefix(r"\??\").unwrap_or(&s).to_owned())
        })?;
    Some(PathBuf::from(text))
}

/// NUL-terminated UTF-16 form of `path` with the extended-length prefix (AC-6.4).
fn wide_extended(path: &Path) -> Vec<u16> {
    extend(path)
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect()
}

/// Adds `\\?\` (or `\\?\UNC\`) to an absolute path. Already extended paths and relative paths
/// are returned unchanged: the prefix switches off all path cleaning, so it only goes on
/// absolute paths that are already clean.
pub fn extend(path: &Path) -> PathBuf {
    let mut comps = path.components();
    let Some(Component::Prefix(p)) = comps.next() else {
        return path.to_path_buf();
    };
    match p.kind() {
        Prefix::Disk(_) => {
            // `C:` plus a root: `C:\dir` becomes `\\?\C:\dir`. A drive-relative `C:dir` is left.
            if !matches!(comps.next(), Some(Component::RootDir)) {
                return path.to_path_buf();
            }
            let mut s = OsString::from(r"\\?\");
            s.push(path.as_os_str());
            PathBuf::from(s)
        }
        Prefix::UNC(..) => {
            // `\\server\share\dir` becomes `\\?\UNC\server\share\dir`.
            let text = path.as_os_str().to_string_lossy();
            match text.strip_prefix(r"\\") {
                Some(rest) => PathBuf::from(format!(r"\\?\UNC\{rest}")),
                None => path.to_path_buf(),
            }
        }
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extends_disk_and_unc_paths_once() {
        assert_eq!(extend(Path::new(r"C:\a\b")), PathBuf::from(r"\\?\C:\a\b"));
        assert_eq!(extend(Path::new(r"C:\")), PathBuf::from(r"\\?\C:\"));
        assert_eq!(
            extend(Path::new(r"\\srv\share\a")),
            PathBuf::from(r"\\?\UNC\srv\share\a")
        );
        assert_eq!(
            extend(Path::new(r"\\?\C:\a")),
            PathBuf::from(r"\\?\C:\a"),
            "already extended"
        );
        assert_eq!(extend(Path::new("rel")), PathBuf::from("rel"));
    }

    #[test]
    fn filetime_conversion() {
        assert_eq!(filetime_to_unix(0), None);
        // 1970-01-01 00:00:00 UTC.
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), Some(0));
    }

    #[test]
    fn cloud_attribute_bits() {
        assert!(has_cloud_attributes(0x40_0000));
        assert!(has_cloud_attributes(0x1000));
        assert!(!has_cloud_attributes(0x20));
    }

    #[test]
    fn reparse_buffer_with_print_name() {
        // Junction: tag, data length, reserved, then offsets and "C:\t" as print name.
        let name: Vec<u8> = "C:\\t".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let sub: Vec<u8> = "\\??\\C:\\t"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut b = Vec::new();
        b.extend(TAG_MOUNT_POINT.to_le_bytes());
        b.extend(0u16.to_le_bytes());
        b.extend(0u16.to_le_bytes());
        b.extend(0u16.to_le_bytes()); // substitute offset
        b.extend((sub.len() as u16).to_le_bytes());
        b.extend((sub.len() as u16).to_le_bytes()); // print offset
        b.extend((name.len() as u16).to_le_bytes());
        b.extend(&sub);
        b.extend(&name);
        assert_eq!(parse_reparse_target(&b), Some(PathBuf::from("C:\\t")));
    }
}
