//! Windows implementation of [`Platform`]. B4 filled in drives, drive type and protected folders,
//! B5 the directory reader (`windows_fs.rs`), H9 the administrator restart (`windows_elevate.rs`).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::windows_elevate;
use super::windows_fs::{extend, has_cloud_attributes, WindowsReader};
use super::{AppDirs, DirReader, FileIdentity, Platform, QuickScanSupport, RawEntry};
use crate::core::contract::{CoreError, DriveInfo, DriveKind};

pub struct WindowsPlatform;

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn file_manager_name(&self) -> &'static str {
        "Explorer"
    }

    fn protected_folders(&self) -> Vec<PathBuf> {
        // The system root, and on every drive the recycle bin and `System Volume Information`
        // (AC-5.1, AC-5.2).
        let mut out = Vec::new();
        out.extend(self.system_root());
        for letter in drive_letters() {
            let root = PathBuf::from(format!("{letter}:\\"));
            out.push(root.join("$Recycle.Bin"));
            out.push(root.join("System Volume Information"));
        }
        out
    }

    fn system_root(&self) -> Option<PathBuf> {
        // `%SystemRoot%`, whatever the drive letter (AC-5.1). `SystemDrive` plus `Windows` is the
        // fallback when the variable is missing.
        let var = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        var.or_else(|| {
            let drive = std::env::var_os("SystemDrive")?;
            Some(PathBuf::from(format!(
                "{}\\Windows",
                drive.to_string_lossy()
            )))
        })
    }

    fn list_drives(&self) -> Result<Vec<DriveInfo>, CoreError> {
        let _guard = ErrorModeGuard::new();
        let mut out = Vec::new();
        for letter in drive_letters() {
            let root = format!("{letter}:\\");
            let wroot = wide(&root);
            // SAFETY: `wroot` is a NUL-terminated UTF-16 string that lives for the call.
            let drive_type = unsafe { GetDriveTypeW(wroot.as_ptr()) };
            let kind = match drive_type {
                DRIVE_FIXED => seek_penalty_kind(letter),
                DRIVE_REMOVABLE => DriveKind::Removable,
                DRIVE_REMOTE => DriveKind::Network,
                // CD drives, RAM disks and unknown types are not scan targets.
                _ => continue,
            };
            // A card reader without a card, or a disconnected share, has no space figures.
            let Some((total, free)) = disk_space(&wroot) else {
                continue;
            };
            out.push(DriveInfo {
                root: PathBuf::from(root),
                label: volume_label(&wroot),
                kind,
                total_bytes: total,
                free_bytes: free,
            });
        }
        Ok(out)
    }

    fn drive_kind(&self, path: &Path) -> DriveKind {
        let _guard = ErrorModeGuard::new();
        match path.components().next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::UNC(..) | Prefix::VerbatimUNC(..) => DriveKind::Network,
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    let letter = char::from(d).to_ascii_uppercase();
                    let wroot = wide(&format!("{letter}:\\"));
                    // SAFETY: `wroot` is a NUL-terminated UTF-16 string that lives for the call.
                    match unsafe { GetDriveTypeW(wroot.as_ptr()) } {
                        DRIVE_FIXED => seek_penalty_kind(letter),
                        DRIVE_REMOVABLE => DriveKind::Removable,
                        DRIVE_REMOTE => DriveKind::Network,
                        _ => DriveKind::Unknown,
                    }
                }
                _ => DriveKind::Unknown,
            },
            _ => DriveKind::Unknown,
        }
    }

    fn cloud_roots(&self) -> Vec<PathBuf> {
        // OneDrive sync roots from the environment (personal, work and the default one), and a
        // `Google Drive` folder in the user profile when it exists (AC-5.5).
        let mut out: Vec<PathBuf> = Vec::new();
        for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
                let p = PathBuf::from(v);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            let g = home.join("Google Drive");
            if g.is_dir() && !out.contains(&g) {
                out.push(g);
            }
        }
        out
    }

    fn is_cloud_placeholder(&self, raw_attributes: u32) -> bool {
        has_cloud_attributes(raw_attributes)
    }

    fn quick_scan_support(&self) -> QuickScanSupport {
        QuickScanSupport::NtfsMetadata
    }

    fn can_elevate(&self) -> bool {
        true
    }

    fn is_elevated(&self) -> bool {
        windows_elevate::is_elevated()
    }

    fn relaunch_elevated(&self, args: &[OsString]) -> Result<(), CoreError> {
        windows_elevate::relaunch(args)
    }

    fn show_in_file_manager(&self, path: &Path) -> Result<(), CoreError> {
        use std::os::windows::process::CommandExt;
        // Explorer wants the plain form (no `\\?\`) with backslashes.
        let plain = crate::core::paths::normalize(path);
        let arg = super::explorer_select_arg(&plain).ok_or_else(|| {
            CoreError::InvalidInput(format!("This path cannot be shown: {}", path.display()))
        })?;
        // Full path of the program, so a file called explorer.exe in the current folder or on
        // the search path is never started.
        let program = self
            .system_root()
            .map(|r| r.join("explorer.exe"))
            .filter(|p| p.is_file())
            .ok_or_else(|| CoreError::Io("Explorer was not found in the Windows folder.".into()))?;
        // `raw_arg` hands the one argument to the program as it is. It is still an argument of
        // one process, not a shell string. Explorer's exit code is not a success signal.
        let mut child = std::process::Command::new(program)
            .raw_arg(arg)
            .spawn()
            .map_err(|e| CoreError::Io(format!("Could not open the file manager: {e}")))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn app_dirs(&self) -> Option<AppDirs> {
        let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
        Some(AppDirs::under(
            PathBuf::from(appdata).join(super::APP_DATA_FOLDER),
        ))
    }

    fn local_utc_offset(&self, utc_secs: i64) -> i32 {
        use super::localtime::{days_from_civil, with_offset};
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
        let utc = with_offset(utc_secs, 0);
        // The call is defined from the year 1601.
        if !(1601..=30_000).contains(&utc.year) {
            return 0;
        }
        let input = SYSTEMTIME {
            wYear: utc.year as u16,
            wMonth: utc.month as u16,
            wDayOfWeek: 0,
            wDay: utc.day as u16,
            wHour: utc.hour as u16,
            wMinute: utc.minute as u16,
            wSecond: utc.second as u16,
            wMilliseconds: 0,
        };
        let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers point to live SYSTEMTIME values; a null zone means "the
        // current time zone".
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &input, &mut local) };
        if ok == 0 {
            return 0;
        }
        let local_secs = days_from_civil(
            i32::from(local.wYear),
            u32::from(local.wMonth),
            u32::from(local.wDay),
        ) * 86_400
            + i64::from(local.wHour) * 3600
            + i64::from(local.wMinute) * 60
            + i64::from(local.wSecond);
        (local_secs - utc_secs) as i32
    }

    fn file_identity(&self, path: &Path) -> Option<FileIdentity> {
        // N3: opening a folder on an empty card reader or an optical drive can raise the
        // "no disk" system box. Keep the box away and skip drives that cannot hold a folder.
        let _guard = ErrorModeGuard::new();
        if !drive_can_be_probed(path) {
            return None;
        }
        WindowsReader.full_identity(path)
    }

    fn link_count(&self, path: &Path) -> Option<u32> {
        WindowsReader.link_count(path)
    }

    fn paths_are_case_insensitive(&self) -> bool {
        true
    }

    fn extend_path(&self, path: &Path) -> PathBuf {
        extend(path)
    }
}

impl DirReader for WindowsPlatform {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        WindowsReader.list_dir(path, out)
    }

    fn dir_identity(&self, path: &Path) -> Option<FileIdentity> {
        WindowsReader.dir_identity(path)
    }

    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        WindowsReader.file_sizes(path)
    }

    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        WindowsReader.link_target(path)
    }

    fn set_background_priority(&self, on: bool) {
        WindowsReader.set_background_priority(on);
    }
}

// GetDriveTypeW results (`windows-sys` keeps them in a module this crate does not enable).
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_CDROM: u32 = 5;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

/// Letters `A` to `Z` of the drives that exist now.
fn drive_letters() -> Vec<char> {
    // SAFETY: no arguments; returns a bit mask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32)
        .filter(|bit| mask & (1 << bit) != 0)
        .filter_map(|bit| char::from_u32(u32::from(b'A') + bit))
        .collect()
}

/// Keeps the "insert a disk" error box away while drives are asked about; restores on drop.
struct ErrorModeGuard(u32);

impl ErrorModeGuard {
    fn new() -> Self {
        let mut old = 0u32;
        // SAFETY: `old` is a valid pointer for the call.
        unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old) };
        Self(old)
    }
}

impl Drop for ErrorModeGuard {
    fn drop(&mut self) {
        let mut old = 0u32;
        // SAFETY: `old` is a valid pointer for the call.
        unsafe { SetThreadErrorMode(self.0, &mut old) };
    }
}

/// Whether a drive of this `GetDriveTypeW` type is worth opening a folder on. Optical drives
/// and missing roots never are; a removable drive only when a medium is in it (`has_medium`).
fn drive_type_allows_probe(drive_type: u32, has_medium: impl FnOnce() -> bool) -> bool {
    match drive_type {
        DRIVE_NO_ROOT_DIR | DRIVE_CDROM => false,
        DRIVE_REMOVABLE => has_medium(),
        _ => true,
    }
}

/// True when the drive that holds `path` may be opened without a "no disk" box: not a CD or
/// DVD drive, and not a removable drive that is empty. Paths with no drive letter (UNC
/// shares) are allowed; the error-mode guard covers them.
fn drive_can_be_probed(path: &Path) -> bool {
    let Some(Component::Prefix(p)) = path.components().next() else {
        return true;
    };
    let (Prefix::Disk(d) | Prefix::VerbatimDisk(d)) = p.kind() else {
        return true;
    };
    let letter = char::from(d).to_ascii_uppercase();
    let wroot = wide(&format!("{letter}:\\"));
    // SAFETY: `wroot` is a NUL-terminated UTF-16 string that lives for the call.
    let drive_type = unsafe { GetDriveTypeW(wroot.as_ptr()) };
    drive_type_allows_probe(drive_type, || disk_space(&wroot).is_some())
}

/// Total and free bytes available to the user, or `None` if the volume cannot be asked.
fn disk_space(wroot: &[u16]) -> Option<(u64, u64)> {
    let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wroot` is NUL-terminated and the three pointers are valid for the call.
    let ok = unsafe { GetDiskFreeSpaceExW(wroot.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some((total, avail))
}

fn volume_label(wroot: &[u16]) -> Option<String> {
    let mut buf = [0u16; 261];
    // SAFETY: `wroot` is NUL-terminated; `buf` is a valid buffer of the length given; the other
    // out parameters are optional and passed as null.
    let ok = unsafe {
        GetVolumeInformationW(
            wroot.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let label = OsString::from_wide(&buf[..len])
        .to_string_lossy()
        .into_owned();
    (!label.is_empty()).then_some(label)
}

/// SSD, HDD or unknown for a fixed drive, from the seek-penalty property (specs, "SSD or HDD
/// detection"). The volume is opened with no access rights, so no administrator rights are
/// needed. Any failure (USB bridge, virtual disk, driver without the property) is `Unknown`.
fn seek_penalty_kind(letter: char) -> DriveKind {
    let path = wide(&format!("\\\\.\\{letter}:"));
    // SAFETY: `path` is NUL-terminated; zero desired access only allows querying properties.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return DriveKind::Unknown;
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut out = DEVICE_SEEK_PENALTY_DESCRIPTOR {
        Version: 0,
        Size: 0,
        IncursSeekPenalty: 0,
    };
    let mut returned = 0u32;
    // SAFETY: `query` and `out` are valid for the sizes given; the handle is open.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            std::ptr::addr_of!(query).cast(),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            std::ptr::addr_of_mut!(out).cast(),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: the handle came from `CreateFileW` above and is closed once.
    unsafe { CloseHandle(handle) };
    if ok == 0 || returned < std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32 {
        DriveKind::Unknown
    } else if out.IncursSeekPenalty != 0 {
        DriveKind::Hdd
    } else {
        DriveKind::Ssd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optical_and_missing_roots_are_never_probed() {
        assert!(!drive_type_allows_probe(DRIVE_CDROM, || true));
        assert!(!drive_type_allows_probe(DRIVE_NO_ROOT_DIR, || true));
    }

    #[test]
    fn removable_drive_is_probed_only_with_a_medium() {
        assert!(!drive_type_allows_probe(DRIVE_REMOVABLE, || false));
        assert!(drive_type_allows_probe(DRIVE_REMOVABLE, || true));
    }

    #[test]
    fn fixed_and_network_drives_are_probed_without_asking_for_space() {
        assert!(drive_type_allows_probe(DRIVE_FIXED, || panic!("not asked")));
        assert!(drive_type_allows_probe(DRIVE_REMOTE, || panic!(
            "not asked"
        )));
    }

    #[test]
    fn unc_and_relative_paths_are_allowed() {
        assert!(drive_can_be_probed(Path::new(r"\\server\share\x")));
        assert!(drive_can_be_probed(Path::new("relative")));
    }

    #[test]
    fn error_mode_guard_restores_the_previous_mode() {
        let mut before = 0u32;
        // SAFETY: valid pointer; setting the same mode back changes nothing.
        unsafe { SetThreadErrorMode(0, &mut before) };
        {
            let _g = ErrorModeGuard::new();
            let mut inside = 0u32;
            unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut inside) };
            assert_eq!(inside & SEM_FAILCRITICALERRORS, SEM_FAILCRITICALERRORS);
        }
        let mut after = 0u32;
        unsafe { SetThreadErrorMode(before, &mut after) };
        assert_eq!(after & SEM_FAILCRITICALERRORS, 0);
    }
}
