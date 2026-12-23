//! Everything that depends on the operating system lives here, behind one trait.
//! The rest of the crate has no Windows, macOS or Linux calls (AC-13.1).
//!
//! `windows`, `macos` and `linux` each provide one implementation, chosen with
//! `cfg(target_os)`. At this stage (B1) they are stubs: they compile and return safe
//! defaults or `CoreError::NotImplemented`. Later tasks fill them in (B4, B8, B13, P2).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use crate::core::contract::{CoreError, DiskHealth, DriveInfo, DriveKind, Unavailable};

#[cfg(target_os = "linux")]
mod linux;
pub mod localtime;
#[cfg(target_os = "macos")]
mod macos;
mod std_fs;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod windows_elevate;
#[cfg(windows)]
mod windows_fs;
#[cfg(windows)]
mod windows_health;
#[cfg(windows)]
mod windows_health_admin;

pub use std_fs::StdReader;

/// What "quick scan" means on this platform (specs, cross-platform).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickScanSupport {
    /// Reads the NTFS file table; needs administrator rights, asked first (Windows).
    NtfsMetadata,
    /// Metadata-only directory walk, same approximate label, no elevation (macOS, Linux).
    MetadataWalk,
}

/// Identity of a file or directory, for hard links and loop detection (device plus inode,
/// or volume serial plus file id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume: u64,
    pub index: u128,
}

/// What a directory entry is, as far as the scanner cares (task B5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawKind {
    File,
    Folder,
    /// Symlink, junction or other reparse point. Never followed.
    Link,
}

/// One entry of a directory listing: everything the full scan needs, from one call.
#[derive(Debug, Clone)]
pub struct RawEntry {
    pub name: OsString,
    pub kind: RawKind,
    /// Logical size in bytes. 0 for folders and links.
    pub size: u64,
    /// Allocated size on disk in bytes. 0 for folders and links.
    pub allocated: u64,
    /// UTC seconds since 1970, if known.
    pub modified: Option<i64>,
    /// Folders: always set when the platform can tell (loop check). Files: set for every file
    /// on Windows, and on Unix only when the file has more than one name (hard-link check).
    /// `volume` is the device number on Unix and 0 on Windows (a scan never leaves its volume
    /// there, because mount points are links).
    pub identity: Option<FileIdentity>,
    /// A cloud placeholder (file or folder): offline or recall-on-access, or a cloud reparse tag.
    pub cloud: bool,
}

/// Reads directories for the full scan. The Windows implementation uses one native call per
/// folder; macOS and Linux use `std::fs` ([`StdReader`]). Everything here is read-only and
/// reads metadata only, never file contents. Paths come in without any extended-length prefix:
/// the Windows reader adds `\\?\` itself.
pub trait DirReader: Send + Sync {
    /// Appends every entry of `path` (not `.` and `..`) to `out`. Entries that vanish during
    /// the listing are left out (AC-3.3). The error kind says why a folder could not be read
    /// (`PermissionDenied`, `NotFound`, or anything else for a device problem).
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()>;

    /// Identity of a folder itself, used for the start folder in the visited-directory check.
    fn dir_identity(&self, path: &Path) -> Option<FileIdentity>;

    /// Size and allocated size read from the file itself (not from a directory listing). The
    /// listing can show a stale size for the second name of a hard link (AC-3.2).
    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)>;

    /// Where a link points, if it can be read.
    fn link_target(&self, path: &Path) -> Option<PathBuf>;

    /// False when `path` can no longer be reached: the drive was removed or the share went away
    /// (AC-11.1).
    fn is_available(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok()
    }

    /// Lowers (`true`) or restores (`false`) the CPU and disk priority of the calling thread.
    /// Best effort; the default does nothing.
    fn set_background_priority(&self, _on: bool) {}
}

/// The reader of the operating system this build targets.
pub fn reader() -> &'static dyn DirReader {
    static CURRENT_READER: Current = Current;
    &CURRENT_READER
}

/// Where the app keeps its own small files (settings and scan history). Everything lives
/// below `root` (`%APPDATA%\FolderLookup\` on Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    /// The app's own data folder. A CSV file may always be saved here (AC-9.5).
    pub root: PathBuf,
    /// The settings file, `<root>/settings.json`.
    pub settings: PathBuf,
    /// The folder of saved scan versions, `<root>/history`.
    pub history: PathBuf,
}

impl AppDirs {
    /// The standard layout below `root`.
    pub fn under(root: PathBuf) -> Self {
        Self {
            settings: root.join("settings.json"),
            history: root.join("history"),
            root,
        }
    }
}

/// Name of the app's data folder.
pub const APP_DATA_FOLDER: &str = "FolderLookup";

/// Argument for `explorer.exe` that selects `path` (AC-8.1): `/select,"C:\a b\c.txt"`. It is
/// one argument of a program, never part of a shell string. `None` when `path` holds a double
/// quote (not valid in Windows names, and it would break the quoting).
pub fn explorer_select_arg(path: &Path) -> Option<OsString> {
    let text = path.as_os_str();
    if text.to_string_lossy().contains('"') {
        return None;
    }
    let mut arg = OsString::from("/select,\"");
    arg.push(text);
    arg.push("\"");
    Some(arg)
}

/// True when Windows cannot show the last name of `path`: a name that ends in a dot or a space
/// is cut by the Win32 layer, so Explorer would select its neighbour `name` and the existence
/// check would look at a different entry (Minor 2). Such names exist on NTFS only through the
/// extended-length form.
pub fn windows_name_cannot_be_shown(path: &Path) -> bool {
    path.file_name()
        .map(|n| n.to_string_lossy())
        .is_some_and(|n| n.ends_with('.') || n.ends_with(' '))
}

/// Arguments for macOS `open`: `-R` reveals the item in Finder and never opens it (AC-8.2).
pub fn macos_reveal_args(path: &Path) -> Vec<OsString> {
    vec![OsString::from("-R"), path.as_os_str().to_owned()]
}

/// Arguments for Linux `xdg-open`: the folder that holds the item, never the item itself
/// (AC-8.2). For a path without a parent (the file system root) it is the path itself.
pub fn linux_open_args(path: &Path) -> Vec<OsString> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    vec![folder.unwrap_or(path).as_os_str().to_owned()]
}

/// Seconds east of UTC at `utc_secs` from the C library's time zone rules (macOS and Linux).
#[cfg(unix)]
pub(crate) fn unix_utc_offset(utc_secs: i64) -> i32 {
    let t = utc_secs as libc::time_t;
    // SAFETY: `tm` is plain data that `localtime_r` fills in; `t` lives for the call.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::localtime_r(&t, &mut tm) };
    if ok.is_null() {
        0
    } else {
        tm.tm_gmtoff as i32
    }
}

/// Folders that are never scanned on Linux (`plan\specs.md`): `/proc`, `/sys`, `/dev`, `/run`
/// and every mount point of a pseudo file system in the mount table text `mounts` (the format
/// of `/proc/self/mounts`).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_protected(mounts: &str) -> Vec<PathBuf> {
    const PSEUDO: [&str; 21] = [
        "proc",
        "sysfs",
        "devtmpfs",
        "devpts",
        "tmpfs",
        "cgroup",
        "cgroup2",
        "securityfs",
        "debugfs",
        "tracefs",
        "configfs",
        "fusectl",
        "pstore",
        "bpf",
        "mqueue",
        "hugetlbfs",
        "autofs",
        "binfmt_misc",
        "efivarfs",
        "selinuxfs",
        "rpc_pipefs",
    ];
    let mut out: Vec<PathBuf> = ["/proc", "/sys", "/dev", "/run"]
        .iter()
        .map(PathBuf::from)
        .collect();
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let (_device, Some(point), Some(fstype)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if PSEUDO.contains(&fstype) || fstype.starts_with("cgroup") {
            let p = PathBuf::from(unescape_mount_field(point));
            if p.has_root() && p.parent().is_some() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The mount table writes a space, tab, newline and backslash as `\040`, `\011`, `\012`, `\134`.
#[cfg(any(target_os = "linux", test))]
fn unescape_mount_field(field: &str) -> String {
    let b = field.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (u32::from(b[i + 1] - b'0') << 6)
                | (u32::from(b[i + 2] - b'0') << 3)
                | u32::from(b[i + 3] - b'0');
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Folders that are never scanned on macOS (`plan\specs.md`): `/System`, `/private/var/vm`, and
/// on `/` and every volume the Spotlight, FSEvents and trash folders. `volumes` holds the
/// mount points found below `/Volumes`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_protected(volumes: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from("/System"), PathBuf::from("/private/var/vm")];
    let mut roots = vec![PathBuf::from("/")];
    roots.extend(volumes.iter().cloned());
    for root in roots {
        for name in [".Spotlight-V100", ".fseventsd", ".Trashes"] {
            out.push(root.join(name));
        }
    }
    out
}

/// Number of names (hard links) of the file `path` points to (macOS and Linux).
#[cfg(unix)]
pub(crate) fn unix_link_count(path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.nlink() as u32)
}

/// Starts `program` with `args` (arguments, never a shell string) and returns at once. The
/// child is waited for on a helper thread so it does not stay a zombie.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn spawn_detached(program: &str, args: &[OsString]) -> Result<(), CoreError> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| CoreError::Io(format!("Could not start {program}: {e}")))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The device requests behind disk health (F14). Read only. `core::health` decides which
/// drives are asked and when; an implementation only sends the queries of `plan\specs.md`.
/// Calls may block; they are made from worker threads.
pub trait HealthProbe: Send + Sync {
    /// The numbers of the physical disks under a drive.
    fn disks_of(&self, drive: &DriveInfo) -> Result<Vec<u32>, Unavailable>;

    /// One disk through the route that needs no administrator rights.
    fn read_disk(&self, disk: u32) -> DiskHealth;

    /// The administrator route, for a disk whose normal reading was `normal`. Called only
    /// when the app is elevated. Returns `normal`, with what could be added.
    fn read_disk_elevated(&self, normal: DiskHealth) -> DiskHealth;
}

/// The health queries of this operating system.
pub fn health_probe() -> Arc<dyn HealthProbe> {
    Arc::new(CurrentProbe)
}

/// The one trait that hides the operating system.
pub trait Platform: Send + Sync {
    /// Short name for diagnostics: `"windows"`, `"macos"` or `"linux"`.
    fn name(&self) -> &'static str;

    /// Product name for neutral UI wording: Explorer, Finder, file manager.
    fn file_manager_name(&self) -> &'static str;

    /// Folders that are never scanned (shown as "skipped: protected"). Includes the system
    /// root on Windows, pseudo file systems on Linux. Never contains user folders.
    fn protected_folders(&self) -> Vec<PathBuf>;

    /// The system root that is never scanned, if the platform has one (`%SystemRoot%`).
    fn system_root(&self) -> Option<PathBuf>;

    /// Mounted drives and volumes with type and space (AC-1.1).
    fn list_drives(&self) -> Result<Vec<DriveInfo>, CoreError>;

    /// SSD, HDD or unknown for the drive holding `path` (AC-4.1).
    fn drive_kind(&self, path: &Path) -> DriveKind;

    /// Cloud sync roots (OneDrive, Google Drive, iCloud Drive, ...), skipped by default.
    fn cloud_roots(&self) -> Vec<PathBuf>;

    /// True when a file with these raw platform attributes is a cloud placeholder
    /// (Windows offline / recall-on-data-access bits). Always false elsewhere.
    fn is_cloud_placeholder(&self, raw_attributes: u32) -> bool;

    /// What quick scan means here.
    fn quick_scan_support(&self) -> QuickScanSupport;

    /// True when the app can restart itself with administrator rights.
    fn can_elevate(&self) -> bool;

    /// True when this process has administrator rights. Read from the system on each call,
    /// never stored in a file.
    fn is_elevated(&self) -> bool;

    /// Restarts the app elevated with `args` (validated, never a shell string). Windows only.
    fn relaunch_elevated(&self, args: &[std::ffi::OsString]) -> Result<(), CoreError>;

    /// Opens the platform file manager with `path` selected where possible (AC-8.1).
    /// The path is an argument, never part of a shell string.
    fn show_in_file_manager(&self, path: &Path) -> Result<(), CoreError>;

    /// Standard folders for settings and history (AC-13.6).
    fn app_dirs(&self) -> Option<AppDirs>;

    /// Seconds east of UTC that the user's time zone has at the UTC moment `utc_secs`
    /// (daylight saving included). 0 when the zone cannot be read.
    fn local_utc_offset(&self, utc_secs: i64) -> i32;

    /// Device and inode (or volume serial and file id) of what `path` points to. Links are
    /// followed, so every alias of a folder gives the same identity. `None` when the file
    /// system gives no usable id.
    fn file_identity(&self, path: &Path) -> Option<FileIdentity>;

    /// Number of names (hard links) of the file `path` points to.
    fn link_count(&self, path: &Path) -> Option<u32>;

    /// True when the file system ignores case in names (Windows, default macOS), so
    /// `Data` and `data` are one folder. Used when paths are compared.
    fn paths_are_case_insensitive(&self) -> bool;

    /// Form of `path` the OS needs to open very long paths. Windows adds `\\?\`; elsewhere
    /// the path is returned unchanged. Used only inside the core.
    fn extend_path(&self, path: &Path) -> PathBuf;
}

#[cfg(target_os = "linux")]
use linux::LinuxPlatform as Current;
#[cfg(target_os = "linux")]
use linux::LinuxPlatform as CurrentProbe;
#[cfg(target_os = "macos")]
use macos::MacPlatform as CurrentProbe;
#[cfg(target_os = "macos")]
use macos::MacPlatform as Current;
#[cfg(windows)]
use windows::WindowsPlatform as Current;
#[cfg(windows)]
use windows_health::WindowsHealth as CurrentProbe;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
compile_error!("Folder Lookup supports Windows, macOS and Linux only.");

/// The implementation for the operating system this build targets.
pub fn current() -> &'static dyn Platform {
    static CURRENT: Current = Current;
    &CURRENT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_platform_is_available_and_stubs_are_safe() {
        let p = current();
        assert!(["windows", "macos", "linux"].contains(&p.name()));
        assert!(!p.file_manager_name().is_empty());
        assert!(!p.is_cloud_placeholder(0));
        // Stubs do not panic.
        let _ = p.protected_folders();
        let _ = p.cloud_roots();
        let _ = p.quick_scan_support();
        let _ = p.extend_path(Path::new("a"));
    }

    #[test]
    fn linux_protected_folders_come_from_the_plan_and_the_mount_table() {
        let mounts = "sysfs /sys sysfs rw 0 0\n\
                      proc /proc proc rw 0 0\n\
                      /dev/sda1 / ext4 rw 0 0\n\
                      cgroup2 /sys/fs/cgroup cgroup2 rw 0 0\n\
                      tmpfs /mnt/ram\\040disk tmpfs rw 0 0\n\
                      /dev/sdb1 /home ext4 rw 0 0\n\
                      garbage\n";
        let p = linux_protected(mounts);
        for want in [
            "/proc",
            "/sys",
            "/dev",
            "/run",
            "/sys/fs/cgroup",
            "/mnt/ram disk",
        ] {
            assert!(p.contains(&PathBuf::from(want)), "{want} missing in {p:?}");
        }
        // Real disks are never protected, and each folder is listed once.
        assert!(!p.contains(&PathBuf::from("/")));
        assert!(!p.contains(&PathBuf::from("/home")));
        assert_eq!(p.iter().filter(|x| **x == Path::new("/proc")).count(), 1);
        // With no mount table the fixed folders remain.
        assert_eq!(linux_protected("").len(), 4);
    }

    #[test]
    fn macos_protected_folders_come_from_the_plan() {
        let p = macos_protected(&[PathBuf::from("/Volumes/Backup")]);
        for want in [
            "/System",
            "/private/var/vm",
            "/.Spotlight-V100",
            "/.fseventsd",
            "/Volumes/Backup/.Trashes",
            "/Volumes/Backup/.Spotlight-V100",
        ] {
            assert!(p.contains(&PathBuf::from(want)), "{want} missing in {p:?}");
        }
        assert!(!p.contains(&PathBuf::from("/Users")));
    }

    #[test]
    fn explorer_argument_is_one_quoted_select_argument() {
        let a = explorer_select_arg(Path::new(r"C:\Data\My Files\a,b.txt")).unwrap();
        assert_eq!(a, OsString::from(r#"/select,"C:\Data\My Files\a,b.txt""#));
        // A shell metacharacter is only data in an argument.
        let a = explorer_select_arg(Path::new(r"C:\x & del y")).unwrap();
        assert_eq!(a, OsString::from(r#"/select,"C:\x & del y""#));
        assert!(explorer_select_arg(Path::new("C:\\a\"b")).is_none());
    }

    #[test]
    fn mac_and_linux_arguments_never_open_the_item() {
        let p = Path::new("/home/me/report.pdf");
        assert_eq!(
            macos_reveal_args(p),
            [OsString::from("-R"), OsString::from("/home/me/report.pdf")]
        );
        // Linux gets the folder, never the file itself.
        assert_eq!(linux_open_args(p), [OsString::from("/home/me")]);
        assert_eq!(linux_open_args(Path::new("/")), [OsString::from("/")]);
        assert_eq!(linux_open_args(Path::new("/top")), [OsString::from("/")]);
    }

    #[test]
    fn app_dirs_layout() {
        let d = AppDirs::under(PathBuf::from("/x/FolderLookup"));
        assert_eq!(d.settings, PathBuf::from("/x/FolderLookup/settings.json"));
        assert_eq!(d.history, PathBuf::from("/x/FolderLookup/history"));
    }
}
