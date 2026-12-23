//! macOS implementation of [`Platform`]. Stub for B1: safe defaults only.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::{
    AppDirs, DirReader, FileIdentity, HealthProbe, Platform, QuickScanSupport, RawEntry, StdReader,
};
use crate::core::contract::{CoreError, DiskBus, DiskHealth, DriveInfo, DriveKind, Unavailable};

pub struct MacPlatform;

impl Platform for MacPlatform {
    fn name(&self) -> &'static str {
        "macos"
    }

    fn file_manager_name(&self) -> &'static str {
        "Finder"
    }

    fn protected_folders(&self) -> Vec<PathBuf> {
        // /System, /private/var/vm and the Spotlight, FSEvents and trash folders of every
        // volume (I7).
        let volumes: Vec<PathBuf> = std::fs::read_dir("/Volumes")
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        super::macos_protected(&volumes)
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
        // `open -R` reveals the item in Finder. It never opens or runs it.
        super::spawn_detached("open", &super::macos_reveal_args(path))
    }

    fn app_dirs(&self) -> Option<AppDirs> {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
        Some(AppDirs::under(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(super::APP_DATA_FOLDER),
        ))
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
        // The default APFS and HFS+ volumes ignore case.
        true
    }

    fn extend_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }
}

/// The portable `std::fs` reader (task B5).
impl DirReader for MacPlatform {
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
}

/// Disk health is prepared only (AC-14.13).
impl HealthProbe for MacPlatform {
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
