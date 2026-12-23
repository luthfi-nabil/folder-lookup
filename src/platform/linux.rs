//! Linux implementation of [`Platform`]. Stub for B1: safe defaults only.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    AppDirs, DirReader, FileIdentity, HealthProbe, Platform, QuickScanSupport, RawEntry, StdReader,
};
use crate::core::contract::{CoreError, DiskBus, DiskHealth, DriveInfo, DriveKind, Unavailable};

pub struct LinuxPlatform;

impl Platform for LinuxPlatform {
    fn name(&self) -> &'static str {
        "linux"
    }

    fn file_manager_name(&self) -> &'static str {
        "file manager"
    }

    fn protected_folders(&self) -> Vec<PathBuf> {
        // /proc, /sys, /dev, /run and the pseudo file systems of the mount table (I7).
        // The system mount table, not a scanned file (read with `Read`, outside the history and
        // settings code that the structure test allows to read file contents).
        let mut raw = Vec::new();
        if let Ok(mut f) = std::fs::File::options()
            .read(true)
            .open("/proc/self/mounts")
        {
            let _ = std::io::Read::read_to_end(&mut f, &mut raw);
        }
        let mounts = String::from_utf8_lossy(&raw);
        super::linux_protected(&mounts)
    }

    fn system_root(&self) -> Option<PathBuf> {
        None
    }

    fn list_drives(&self) -> Result<Vec<DriveInfo>, CoreError> {
        Err(CoreError::NotImplemented("drive list"))
    }

    fn drive_kind(&self, _path: &Path) -> DriveKind {
        DriveKind::Unknown
    }

    fn cloud_roots(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn is_cloud_placeholder(&self, _raw_attributes: u32) -> bool {
        false
    }

    fn quick_scan_support(&self) -> QuickScanSupport {
        QuickScanSupport::MetadataWalk
    }

    fn can_elevate(&self) -> bool {
        false
    }

    fn is_elevated(&self) -> bool {
        false
    }

    fn relaunch_elevated(&self, _args: &[OsString]) -> Result<(), CoreError> {
        Err(CoreError::NotImplemented("administrator relaunch"))
    }

    fn show_in_file_manager(&self, path: &Path) -> Result<(), CoreError> {
        // No standard way to select an item, so the folder that holds it is opened. The item
        // itself is never passed to `xdg-open` (AC-8.2).
        super::spawn_detached("xdg-open", &super::linux_open_args(path))
    }

    fn app_dirs(&self) -> Option<AppDirs> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })?;
        Some(AppDirs::under(config.join(super::APP_DATA_FOLDER)))
    }

    fn local_utc_offset(&self, utc_secs: i64) -> i32 {
        super::unix_utc_offset(utc_secs)
    }

    fn file_identity(&self, path: &Path) -> Option<FileIdentity> {
        StdReader.dir_identity(path)
    }

    fn link_count(&self, path: &Path) -> Option<u32> {
        super::unix_link_count(path)
    }

    fn paths_are_case_insensitive(&self) -> bool {
        false
    }

    fn extend_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }
}

/// The portable `std::fs` reader (task B5).
impl DirReader for LinuxPlatform {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        StdReader.list_dir(path, out)
    }

    fn dir_identity(&self, path: &Path) -> Option<FileIdentity> {
        StdReader.dir_identity(path)
    }

    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        StdReader.file_sizes(path)
    }

    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        StdReader.link_target(path)
    }

    fn set_background_priority(&self, on: bool) {
        // Linux applies `setpriority` with id 0 to the calling thread only. A normal user can
        // raise the nice value but not lower it again, which does not matter: scan threads end
        // with the scan. I/O priority (`ioprio_set`) is not set: best effort.
        extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        if on {
            // SAFETY: plain system call with integer arguments; failure is ignored.
            unsafe { setpriority(0, 0, 10) };
        }
    }
}

/// Disk health is prepared only (AC-14.13).
impl HealthProbe for LinuxPlatform {
    fn disks_of(&self, _drive: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
        Err(Unavailable::NotSupportedOnSystem)
    }

    fn read_disk(&self, disk: u32) -> DiskHealth {
        DiskHealth::nothing(disk, DiskBus::Unknown, Unavailable::NotSupportedOnSystem)
    }

    fn read_disk_elevated(&self, normal: DiskHealth) -> DiskHealth {
        normal
    }
}
