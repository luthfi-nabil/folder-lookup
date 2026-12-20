//! Drive list and drive lookup for the start screen (task B4).
//!
//! The operating system is asked through [`crate::platform`]; this file only adds the neutral
//! parts: sorting, finding the drive that holds a path, and the label shown in the picker.

use std::path::Path;

use super::contract::{CoreError, DriveInfo, DriveKind};
use super::paths::{is_inside, is_root, normalize, same_path};
use crate::platform;

/// Every mounted drive with its type and space (AC-1.1), in a stable order: drive roots sorted
/// by name. Drives that cannot be asked (no media, disconnected share) are left out.
pub fn list_drives() -> Result<Vec<DriveInfo>, CoreError> {
    let mut drives = platform::current().list_drives()?;
    sort_drives(&mut drives);
    Ok(drives)
}

/// Sorts by root path, ignoring case.
pub fn sort_drives(drives: &mut [DriveInfo]) {
    drives.sort_by_key(|d| d.root.to_string_lossy().to_lowercase());
}

/// The kind of the drive that holds `path`: the drive in `drives` with the longest matching
/// root, or the platform's own answer when none matches (AC-4.1).
pub fn kind_of_path(path: &Path, drives: &[DriveInfo]) -> DriveKind {
    match drive_containing(path, drives) {
        Some(d) => d.kind,
        None => platform::current().drive_kind(path),
    }
}

/// The drive whose root contains `path`. With nested mount points the deepest root wins.
pub fn drive_containing<'a>(path: &Path, drives: &'a [DriveInfo]) -> Option<&'a DriveInfo> {
    let ci = platform::current().paths_are_case_insensitive();
    drives
        .iter()
        .filter(|d| is_inside(path, &d.root, ci))
        .max_by_key(|d| normalize(&d.root).components().count())
}

/// True when `path` is exactly the top of one of `drives`: a whole-drive scan.
pub fn is_whole_drive(path: &Path, drives: &[DriveInfo]) -> bool {
    let ci = platform::current().paths_are_case_insensitive();
    is_root(path) || drives.iter().any(|d| same_path(path, &d.root, ci))
}

/// One line for the picker, for example `C:\ (Windows) - SSD - 120.5 GB free of 476.9 GB`.
pub fn describe(drive: &DriveInfo) -> String {
    let name = drive.root.display().to_string();
    let label = match &drive.label {
        Some(l) => format!(" ({l})"),
        None => String::new(),
    };
    format!(
        "{name}{label} - {} - {} free of {}",
        drive.kind.label(),
        format_bytes(drive.free_bytes),
        format_bytes(drive.total_bytes)
    )
}

/// Bytes in decimal units with one decimal: `0 B`, `512 B`, `1.5 KB`, `120.5 GB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn drive(root: &str, kind: DriveKind, total: u64, free: u64, label: Option<&str>) -> DriveInfo {
        DriveInfo {
            root: PathBuf::from(root),
            label: label.map(str::to_owned),
            kind,
            total_bytes: total,
            free_bytes: free,
        }
    }

    #[test]
    fn bytes_are_formatted_with_decimal_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1_500), "1.5 KB");
        assert_eq!(format_bytes(120_500_000_000), "120.5 GB");
        assert_eq!(format_bytes(2_000_000_000_000), "2.0 TB");
        assert_eq!(format_bytes(u64::MAX), "18446744.1 TB");
    }

    #[test]
    fn picker_line_has_type_label_and_space() {
        let d = drive(
            "C:\\",
            DriveKind::Ssd,
            476_900_000_000,
            120_500_000_000,
            Some("Windows"),
        );
        assert_eq!(
            describe(&d),
            "C:\\ (Windows) - SSD - 120.5 GB free of 476.9 GB"
        );
        let n = drive("Z:\\", DriveKind::Network, 1_000, 500, None);
        assert_eq!(describe(&n), "Z:\\ - Network - 500 B free of 1.0 KB");
    }

    #[test]
    fn drives_sort_by_root_ignoring_case() {
        let mut v = vec![
            drive("d:\\", DriveKind::Hdd, 1, 1, None),
            drive("C:\\", DriveKind::Ssd, 1, 1, None),
            drive("B:\\", DriveKind::Removable, 1, 1, None),
        ];
        sort_drives(&mut v);
        let roots: Vec<_> = v
            .iter()
            .map(|d| d.root.to_string_lossy().into_owned())
            .collect();
        assert_eq!(roots, ["B:\\", "C:\\", "d:\\"]);
    }

    #[cfg(windows)]
    #[test]
    fn the_deepest_matching_drive_wins() {
        let drives = vec![
            drive(r"C:\", DriveKind::Ssd, 1, 1, None),
            drive(r"C:\Mount\Archive", DriveKind::Hdd, 1, 1, None),
            drive(r"D:\", DriveKind::Network, 1, 1, None),
        ];
        assert_eq!(
            kind_of_path(Path::new(r"c:\Users\me"), &drives),
            DriveKind::Ssd
        );
        assert_eq!(
            kind_of_path(Path::new(r"C:\Mount\Archive\x"), &drives),
            DriveKind::Hdd
        );
        assert_eq!(
            kind_of_path(Path::new(r"C:\Mount\Archive2"), &drives),
            DriveKind::Ssd
        );
        assert_eq!(
            kind_of_path(Path::new(r"D:\x"), &drives),
            DriveKind::Network
        );
        assert!(is_whole_drive(Path::new(r"d:\"), &drives));
        assert!(is_whole_drive(Path::new(r"C:\Mount\Archive\"), &drives));
        assert!(!is_whole_drive(Path::new(r"C:\Users"), &drives));
    }

    #[cfg(windows)]
    #[test]
    fn real_drives_are_listed_with_type_and_space() {
        let drives = list_drives().expect("drive list");
        assert!(
            !drives.is_empty(),
            "a Windows machine has at least one drive"
        );
        let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let c = drives
            .iter()
            .find(|d| {
                d.root
                    .to_string_lossy()
                    .to_uppercase()
                    .starts_with(&system_drive.to_uppercase())
            })
            .expect("the system drive is listed");
        assert!(c.total_bytes > 0);
        assert!(c.free_bytes <= c.total_bytes);
        assert_ne!(c.kind, DriveKind::Removable);
        // Sorted, no duplicates.
        let roots: Vec<_> = drives.iter().map(|d| d.root.clone()).collect();
        let mut sorted = roots.clone();
        sorted.sort_by_key(|r| r.to_string_lossy().to_lowercase());
        assert_eq!(roots, sorted);
        sorted.dedup();
        assert_eq!(sorted.len(), roots.len());
        // The kind for a path below the drive matches the drive.
        let below = c.root.join("Users");
        assert_eq!(kind_of_path(&below, &drives), c.kind);
        assert_eq!(platform::current().drive_kind(&c.root), c.kind);
        // The picker line never panics and names the kind.
        assert!(describe(c).contains(c.kind.label()));
    }

    #[cfg(windows)]
    #[test]
    fn protected_folders_cover_the_system_root_and_per_drive_folders() {
        let p = platform::current();
        let list = p.protected_folders();
        let root = p.system_root().expect("SystemRoot");
        assert!(list.contains(&root));
        assert!(list.iter().any(|f| f.ends_with("$Recycle.Bin")));
        assert!(list
            .iter()
            .any(|f| f.ends_with("System Volume Information")));
    }

    /// Run by hand to see what this machine reports:
    /// `cargo test --lib print_real_drives -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_real_drives() {
        for d in list_drives().expect("drive list") {
            println!("{}", describe(&d));
        }
    }

    #[test]
    fn a_missing_drive_gives_a_kind_not_a_panic() {
        let k = kind_of_path(Path::new("definitely-relative"), &[]);
        let _ = k.label();
    }
}
