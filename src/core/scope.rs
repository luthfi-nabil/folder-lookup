//! Scope rules for a full scan (task B5): which folders are read and which are only listed.
//!
//! * The system root and the other protected folders are listed as "skipped: protected" and
//!   their size is not counted (AC-5.1, AC-5.2). The scan of a drive root therefore shows them
//!   but never reads them.
//! * Cloud sync roots are listed as "skipped: cloud" unless the user ticked "include cloud
//!   folders", or picked a start point inside a cloud root (AC-5.5).
//! * `C:\Users`, `Program Files` and the like are ordinary folders (AC-5.3): nothing here
//!   mentions them.
//!
//! The rules compare paths by components ([`paths::is_inside`]), so case, a trailing separator
//! or a `\\?\` prefix do not matter. A scan visits hundreds of thousands of folders, so a cheap
//! check of the folder's own name comes first and the full comparison runs only for the few
//! names that match a protected or cloud folder.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::contract::ScanOptions;
use super::paths::{is_inside, normalize, same_path};
use crate::platform::{self, FileIdentity};

/// What to do with a folder found during the walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeDecision {
    /// Read it.
    Scan,
    /// List it as "skipped: protected".
    Protected,
    /// List it as "skipped: cloud".
    Cloud,
}

/// The rules for one start point.
#[derive(Debug, Clone)]
pub struct ScopeRules {
    case_insensitive: bool,
    protected: Vec<PathBuf>,
    protected_names: HashSet<String>,
    /// Cloud roots to skip. Empty when the user included cloud folders or started inside one.
    cloud: Vec<PathBuf>,
    cloud_names: HashSet<String>,
    skip_cloud_placeholders: bool,
    /// Identities (volume and file id) of the protected and cloud folders that exist, to
    /// recognise them under another name (`\\localhost\C$\Windows`, a `subst` drive).
    protected_ids: Vec<FileIdentity>,
    cloud_ids: Vec<FileIdentity>,
    /// Set when the start path is an alias: the typed start and where it really is. Folder
    /// paths below the typed start are translated to the real location before they are matched.
    alias: Option<(PathBuf, PathBuf)>,
}

impl ScopeRules {
    /// Rules for a scan that starts at `start`. `extra_protected` holds protected folders
    /// besides `options.system_root` (recycle bin, `System Volume Information`, pseudo file
    /// systems). `options.cloud_roots` and `options.include_cloud` come from the request.
    pub fn new(
        start: &Path,
        options: &ScanOptions,
        extra_protected: &[PathBuf],
        case_insensitive: bool,
    ) -> Self {
        Self::for_start(start, start, options, extra_protected, case_insensitive)
    }

    /// Like [`ScopeRules::new`] for a start point that may be an alias. `start` is the path the
    /// walk builds its folder paths from (what the user typed); `resolved` is where it really
    /// is (junctions and links followed, see `CheckedPath::resolved`). Protected and cloud
    /// folders are matched against the real location, so `D:\jump\Windows` is the Windows
    /// folder when `D:\jump` is a junction to `C:\` (B1).
    pub fn for_start(
        start: &Path,
        resolved: &Path,
        options: &ScanOptions,
        extra_protected: &[PathBuf],
        case_insensitive: bool,
    ) -> Self {
        let protected: Vec<PathBuf> = options
            .system_root
            .iter()
            .chain(extra_protected.iter())
            .map(|p| normalize(p))
            .collect();
        let start_in_cloud = options.cloud_roots.iter().any(|c| {
            is_inside(start, c, case_insensitive) || is_inside(resolved, c, case_insensitive)
        });
        let skip_cloud = !options.include_cloud && !start_in_cloud;
        let cloud: Vec<PathBuf> = if skip_cloud {
            options.cloud_roots.iter().map(|p| normalize(p)).collect()
        } else {
            Vec::new()
        };
        let alias = (!same_path(start, resolved, case_insensitive))
            .then(|| (normalize(start), normalize(resolved)));
        let ids = |paths: &[PathBuf]| -> Vec<FileIdentity> {
            let p = platform::current();
            paths.iter().filter_map(|f| p.file_identity(f)).collect()
        };
        Self {
            case_insensitive,
            protected_names: last_names(&protected, case_insensitive),
            cloud_names: last_names(&cloud, case_insensitive),
            protected_ids: ids(&protected),
            cloud_ids: ids(&cloud),
            protected,
            cloud,
            skip_cloud_placeholders: skip_cloud,
            alias,
        }
    }

    /// True when `start` itself is protected or inside a protected folder.
    pub fn is_protected_start(&self, start: &Path) -> bool {
        self.protected
            .iter()
            .any(|p| is_inside(start, p, self.case_insensitive))
    }

    /// `path` (below the typed start) at its real location.
    fn real(&self, path: PathBuf) -> PathBuf {
        match &self.alias {
            Some((typed, resolved)) if is_inside(&path, typed, self.case_insensitive) => {
                let skip = normalize(typed).components().count();
                let mut out = resolved.clone();
                out.extend(
                    normalize(&path)
                        .components()
                        .skip(skip)
                        .map(|c| c.as_os_str()),
                );
                out
            }
            _ => path,
        }
    }

    /// Decision for the folder `name` inside `parent`.
    pub fn classify_folder(&self, parent: &Path, name: &OsStr) -> ScopeDecision {
        if self.protected.is_empty() && self.cloud.is_empty() {
            return ScopeDecision::Scan;
        }
        let key = fold(name, self.case_insensitive);
        let protected_hit = self.protected_names.contains(&key);
        let cloud_hit = self.cloud_names.contains(&key);
        if !protected_hit && !cloud_hit {
            return ScopeDecision::Scan;
        }
        let typed = parent.join(name);
        let real = self.real(typed.clone());
        let same = |list: &[PathBuf]| {
            list.iter().any(|p| {
                same_path(&typed, p, self.case_insensitive)
                    || same_path(&real, p, self.case_insensitive)
            })
        };
        // The name matched, so this is one of the few folders worth an identity check: the same
        // folder under another path (`\\localhost\C$\Windows`) has the same volume and file id.
        let identity = |ids: &[FileIdentity]| {
            !ids.is_empty()
                && platform::current()
                    .file_identity(&real)
                    .is_some_and(|id| ids.contains(&id))
        };
        if protected_hit && (same(&self.protected) || identity(&self.protected_ids)) {
            return ScopeDecision::Protected;
        }
        if cloud_hit && (same(&self.cloud) || identity(&self.cloud_ids)) {
            return ScopeDecision::Cloud;
        }
        ScopeDecision::Scan
    }

    /// True when a folder flagged as a cloud placeholder by the file system is skipped
    /// (not included, and the start point is not inside a cloud root).
    pub fn skips_cloud_placeholders(&self) -> bool {
        self.skip_cloud_placeholders
    }
}

fn fold(name: &OsStr, case_insensitive: bool) -> String {
    let s = name.to_string_lossy();
    if case_insensitive {
        s.to_lowercase()
    } else {
        s.into_owned()
    }
}

fn last_names(paths: &[PathBuf], case_insensitive: bool) -> HashSet<String> {
    paths
        .iter()
        .filter_map(|p| p.file_name())
        .map(|n| fold(n, case_insensitive))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{ScanKind, ScanMode};

    fn opts(system: Option<&str>, clouds: &[&str], include: bool) -> ScanOptions {
        let mut o = ScanOptions::new(ScanKind::Full, ScanMode::Performance);
        o.system_root = system.map(PathBuf::from);
        o.cloud_roots = clouds.iter().map(PathBuf::from).collect();
        o.include_cloud = include;
        o
    }

    fn root() -> PathBuf {
        // A path that is absolute on the platform running the test.
        std::env::temp_dir().join("scope-test-root")
    }

    #[test]
    fn system_root_is_protected_at_any_case_and_depth_of_check() {
        let r = root();
        let o = opts(Some(r.join("Windows").to_str().unwrap()), &[], false);
        let rules = ScopeRules::new(&r, &o, &[], true);
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("windows")),
            ScopeDecision::Protected
        );
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("WINDOWS")),
            ScopeDecision::Protected
        );
        // A folder with the same name somewhere else is not the system root.
        assert_eq!(
            rules.classify_folder(&r.join("Users"), OsStr::new("Windows")),
            ScopeDecision::Scan
        );
        // Case matters when the file system is case sensitive.
        let rules = ScopeRules::new(&r, &o, &[], false);
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("windows")),
            ScopeDecision::Scan
        );
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("Windows")),
            ScopeDecision::Protected
        );
    }

    #[test]
    fn user_folders_are_scanned() {
        // AC-5.3: Users, Program Files and ProgramData are ordinary folders.
        let r = root();
        let o = opts(Some(r.join("Windows").to_str().unwrap()), &[], false);
        let rules = ScopeRules::new(&r, &o, &[r.join("$Recycle.Bin")], true);
        for n in [
            "Users",
            "Program Files",
            "Program Files (x86)",
            "ProgramData",
        ] {
            assert_eq!(
                rules.classify_folder(&r, OsStr::new(n)),
                ScopeDecision::Scan,
                "{n}"
            );
        }
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("$recycle.bin")),
            ScopeDecision::Protected
        );
    }

    #[test]
    fn start_inside_the_system_root_is_protected() {
        let r = root();
        let o = opts(Some(r.join("Windows").to_str().unwrap()), &[], false);
        let rules = ScopeRules::new(&r, &o, &[], true);
        assert!(rules.is_protected_start(&r.join("Windows")));
        assert!(rules.is_protected_start(&r.join("WINDOWS").join("WinSxS")));
        assert!(!rules.is_protected_start(&r.join("Windows2")));
        assert!(!rules.is_protected_start(&r));
    }

    #[test]
    fn cloud_root_skipped_unless_included_or_start_inside() {
        let r = root();
        let cloud = r.join("OneDrive");
        let o = opts(None, &[cloud.to_str().unwrap()], false);
        let rules = ScopeRules::new(&r, &o, &[], true);
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("OneDrive")),
            ScopeDecision::Cloud
        );
        assert!(rules.skips_cloud_placeholders());

        // "Include cloud folders" ticked.
        let o2 = opts(None, &[cloud.to_str().unwrap()], true);
        let rules = ScopeRules::new(&r, &o2, &[], true);
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("OneDrive")),
            ScopeDecision::Scan
        );
        assert!(!rules.skips_cloud_placeholders());

        // The user picked a folder inside the cloud root (or the root itself).
        for start in [cloud.clone(), cloud.join("Docs")] {
            let rules = ScopeRules::new(&start, &o, &[], true);
            assert_eq!(
                rules.classify_folder(&start, OsStr::new("OneDrive")),
                ScopeDecision::Scan
            );
            assert!(!rules.skips_cloud_placeholders());
        }
    }

    #[test]
    fn an_alias_start_is_matched_by_its_real_location() {
        // B1: the walk builds paths from the typed start `jump`; the folders are matched at
        // the real place `disk`.
        let r = root();
        let disk = r.join("disk");
        let jump = r.join("jump");
        let o = opts(
            Some(disk.join("Windows").to_str().unwrap()),
            &[disk.join("OneDrive").to_str().unwrap()],
            false,
        );
        let rules = ScopeRules::for_start(&jump, &disk, &o, &[], true);
        assert_eq!(
            rules.classify_folder(&jump, OsStr::new("Windows")),
            ScopeDecision::Protected
        );
        assert_eq!(
            rules.classify_folder(&jump, OsStr::new("onedrive")),
            ScopeDecision::Cloud
        );
        assert_eq!(
            rules.classify_folder(&jump.join("Users"), OsStr::new("Windows")),
            ScopeDecision::Scan
        );
        // Without the real location the alias hides both (the bug this guards against).
        let blind = ScopeRules::new(&jump, &o, &[], true);
        assert_eq!(
            blind.classify_folder(&jump, OsStr::new("Windows")),
            ScopeDecision::Scan
        );
    }

    #[test]
    fn no_rules_means_everything_is_scanned() {
        let r = root();
        let rules = ScopeRules::new(&r, &opts(None, &[], false), &[], true);
        assert_eq!(
            rules.classify_folder(&r, OsStr::new("Windows")),
            ScopeDecision::Scan
        );
    }
}
