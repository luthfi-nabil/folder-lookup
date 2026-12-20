//! Checks on a path the user picks or pastes as a scan start point (task B4).
//!
//! * [`PathPolicy`] says what is protected (the system root and other protected folders) and
//!   whether the file system ignores case. The app fills it from the platform with
//!   [`PathPolicy::from_platform`]; tests point it at fake folders.
//! * [`check_start_path`] returns the cleaned path, or the error the UI shows (AC-1.3, AC-5.4).
//! * [`is_inside`] and [`same_path`] compare paths by components, not by text: `/` or `\`,
//!   a trailing separator, `.` and `..`, a `\\?\` prefix and (on Windows) case do not matter.
//!
//! The checks only look at metadata. Nothing is opened, run or modified.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf, Prefix};

use super::contract::CoreError;
use crate::platform;

/// What the checks treat as protected, and how names compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPolicy {
    /// The system root (`%SystemRoot%`). Neither it nor anything inside it is a valid start
    /// point (AC-5.1, AC-5.4).
    pub system_root: Option<PathBuf>,
    /// Other protected folders (recycle bin, `System Volume Information`, pseudo file
    /// systems). Refused the same way.
    pub protected: Vec<PathBuf>,
    /// True when `Data` and `data` are the same folder.
    pub case_insensitive: bool,
}

impl PathPolicy {
    /// The policy of the running platform.
    pub fn from_platform() -> Self {
        let p = platform::current();
        Self {
            system_root: p.system_root(),
            protected: p.protected_folders(),
            case_insensitive: p.paths_are_case_insensitive(),
        }
    }

    /// A policy with nothing protected.
    pub fn open(case_insensitive: bool) -> Self {
        Self {
            system_root: None,
            protected: Vec::new(),
            case_insensitive,
        }
    }

    /// True if `path` is a protected folder or lies inside one (compared by components).
    pub fn is_protected(&self, path: &Path) -> bool {
        self.system_root
            .iter()
            .chain(self.protected.iter())
            .any(|p| is_inside(path, p, self.case_insensitive))
    }
}

/// A start point that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedPath {
    /// The path as the scan should use it: absolute, cleaned (no `.`, `..`, doubled or trailing
    /// separators), and without a leading `\\?\` that the user typed.
    pub path: PathBuf,
    /// True when `path` is the top of a drive or volume (`C:\`, `/`). The result is then a
    /// whole-drive scan (affects where CSV may be saved, AC-9.5).
    pub is_drive_root: bool,
    /// Where `path` really is, after junctions, symbolic links, mapped and `subst` drives and
    /// short names are resolved. The scope rules (protected and cloud folders) compare against
    /// this form, so a link into the system drive cannot hide the Windows folder (B1). The UI
    /// keeps showing `path`, the text the user typed.
    pub resolved: PathBuf,
}

/// Checks a path typed, pasted or picked as a start point, in this order:
///
/// 1. Empty text gives [`CoreError::InvalidInput`]. Surrounding spaces and quotes are removed.
/// 2. A protected folder, or anything inside one, gives [`CoreError::SystemFolderRefused`]
///    (AC-5.4), also when written with other case, a trailing slash or `..`.
/// 3. A missing path gives [`CoreError::PathNotFound`], a file gives
///    [`CoreError::InvalidInput`], a folder that cannot be listed gives
///    [`CoreError::NotReadable`] (AC-1.3).
/// 4. The real location is checked again (junctions, symbolic links and short `PROGRA~1`
///    names are resolved), so a link into the system root is refused too.
pub fn check_start_path(input: &Path, policy: &PathPolicy) -> Result<CheckedPath, CoreError> {
    let trimmed = clean_user_text(input);
    if trimmed.as_os_str().is_empty() {
        return Err(CoreError::InvalidInput(
            "Enter or choose a folder to scan.".into(),
        ));
    }
    let path = normalize(&trimmed);
    if policy.is_protected(&path) {
        return Err(CoreError::SystemFolderRefused(path));
    }
    let meta = match fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return Err(map_io_error(&path, &e)),
    };
    if !meta.is_dir() {
        return Err(CoreError::InvalidInput(format!(
            "{} is a file. Choose a folder or a drive.",
            path.display()
        )));
    }
    // The real location is checked before the folder is listed, so an alias of a protected
    // folder is refused without being opened (N8).
    let resolved = fs::canonicalize(&path)
        .map(|r| normalize(&r))
        .unwrap_or_else(|_| path.clone());
    if policy.is_protected(&resolved) || is_same_as_protected(&resolved, policy) {
        return Err(CoreError::SystemFolderRefused(path));
    }
    // Listing the folder proves it can be read; the first entry is enough.
    match fs::read_dir(&path) {
        Ok(mut it) => {
            if let Some(Err(e)) = it.next() {
                if e.kind() == ErrorKind::PermissionDenied {
                    return Err(CoreError::NotReadable(path));
                }
            }
        }
        Err(e) => return Err(map_io_error(&path, &e)),
    }
    let is_drive_root = is_root(&path);
    Ok(CheckedPath {
        path,
        is_drive_root,
        resolved,
    })
}

/// True when `path` or one of its parents is the very same folder as a protected folder, by
/// file identity (volume and file id). Text comparison cannot see `\\localhost\C$\Windows`,
/// a `subst` drive or a volume mounted in a folder; the identity can.
fn is_same_as_protected(path: &Path, policy: &PathPolicy) -> bool {
    let p = platform::current();
    let ids: Vec<_> = policy
        .system_root
        .iter()
        .chain(policy.protected.iter())
        .filter_map(|f| p.file_identity(f))
        .collect();
    if ids.is_empty() {
        return false;
    }
    path.ancestors()
        .filter(|a| !a.as_os_str().is_empty())
        .filter_map(|a| p.file_identity(a))
        .any(|id| ids.contains(&id))
}

fn map_io_error(path: &Path, e: &std::io::Error) -> CoreError {
    match e.kind() {
        ErrorKind::NotFound => CoreError::PathNotFound(path.to_path_buf()),
        ErrorKind::PermissionDenied => CoreError::NotReadable(path.to_path_buf()),
        _ => match e.raw_os_error() {
            // Windows: 3 path not found, 53 and 67 network path or name not found.
            Some(3) | Some(53) | Some(67) if cfg!(windows) => {
                CoreError::PathNotFound(path.to_path_buf())
            }
            _ => CoreError::Io(format!("{}: {e}", path.display())),
        },
    }
}

/// Removes spaces and one pair of matching quotes that a paste often carries.
fn clean_user_text(input: &Path) -> PathBuf {
    let s = input.to_string_lossy();
    let t = s.trim();
    let t = if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].trim()
    } else {
        t
    };
    // Keep the original bytes when nothing was removed (names that are not valid text).
    if t.len() == s.len() {
        input.to_path_buf()
    } else {
        PathBuf::from(t)
    }
}

/// Makes `path` absolute and removes `.`, `..` and doubled or trailing separators, without
/// touching the file system. A leading `\\?\` or `\\?\UNC\` is turned into the normal form.
pub fn normalize(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::Prefix(p) => {
                let s: OsString = match p.kind() {
                    Prefix::VerbatimDisk(d) | Prefix::Disk(d) => {
                        format!("{}:", char::from(d)).into()
                    }
                    Prefix::VerbatimUNC(server, share) | Prefix::UNC(server, share) => {
                        let mut s = OsString::from(r"\\");
                        s.push(server);
                        s.push(r"\");
                        s.push(share);
                        s
                    }
                    _ => p.as_os_str().to_owned(),
                };
                out.push(s);
            }
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Never above the root.
                let keep_root = out.has_root() && out.parent().is_none();
                if !keep_root {
                    out.pop();
                }
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// The components of the normalized path, lowercased when `case_insensitive`.
fn key(path: &Path, case_insensitive: bool) -> Vec<String> {
    normalize(path)
        .components()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if case_insensitive {
                s.to_lowercase()
            } else {
                s.into_owned()
            }
        })
        .collect()
}

/// True if `path` and `other` are the same location, compared by components.
pub fn same_path(path: &Path, other: &Path, case_insensitive: bool) -> bool {
    key(path, case_insensitive) == key(other, case_insensitive)
}

/// True if `path` is `folder` itself or lies inside it, compared by components. `C:\Data2` is
/// not inside `C:\Data`. Used for the system root and for the CSV destination rule (AC-9.5).
pub fn is_inside(path: &Path, folder: &Path, case_insensitive: bool) -> bool {
    let p = key(path, case_insensitive);
    let f = key(folder, case_insensitive);
    !f.is_empty() && p.len() >= f.len() && p[..f.len()] == f[..]
}

/// True if `path` has no parent: `C:\`, `\\server\share\` or `/`.
pub fn is_root(path: &Path) -> bool {
    let n = normalize(path);
    n.parent().is_none() && n.has_root()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A scratch folder below the system temp folder, removed when dropped. It only ever
    /// holds folders and files this test made.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "folder-lookup-test-{}-{}-{tag}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(&dir).map(|p| normalize(&p)).unwrap_or(dir))
        }
        fn make(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn policy(root: &Path, ci: bool) -> PathPolicy {
        PathPolicy {
            system_root: Some(root.to_path_buf()),
            protected: Vec::new(),
            case_insensitive: ci,
        }
    }

    #[test]
    fn normalize_cleans_separators_dots_and_parents() {
        let s = Scratch::new("norm");
        let a = s.make("a");
        let messy = a.join(".").join("b").join("..").join("");
        assert_eq!(normalize(&messy), a);
        // `..` cannot climb above the root.
        let mut up = PathBuf::new();
        for _ in 0..60 {
            up.push("..");
        }
        let top = normalize(&s.0.join(up));
        assert!(top.parent().is_none() && top.has_root());
        assert!(is_root(&top));
        assert!(!is_root(&a));
    }

    #[test]
    fn inside_means_whole_components() {
        let s = Scratch::new("inside");
        let data = s.0.join("Data");
        let data2 = s.0.join("Data2");
        assert!(is_inside(&data, &data, false));
        assert!(is_inside(&data.join("x").join("y"), &data, false));
        assert!(is_inside(&data.join("x").join(".."), &data, false));
        assert!(!is_inside(&data2, &data, false));
        assert!(!is_inside(&s.0, &data, false));
        // The empty folder path contains nothing.
        assert!(!is_inside(&data, Path::new(""), false));
        // Case.
        let lower = s.0.join("data").join("x");
        assert!(!is_inside(&lower, &data, false));
        assert!(is_inside(&lower, &data, true));
        assert!(same_path(&data, &s.0.join("DATA").join(""), true));
        assert!(!same_path(&data, &data2, true));
    }

    #[test]
    fn empty_and_quoted_input() {
        let p = PathPolicy::open(false);
        assert!(matches!(
            check_start_path(Path::new(""), &p),
            Err(CoreError::InvalidInput(_))
        ));
        assert!(matches!(
            check_start_path(Path::new("   "), &p),
            Err(CoreError::InvalidInput(_))
        ));
        let s = Scratch::new("quoted");
        let quoted = format!("  \"{}\"  ", s.0.display());
        let ok = check_start_path(Path::new(&quoted), &p).unwrap();
        assert_eq!(ok.path, s.0);
        assert!(!ok.is_drive_root);
    }

    #[test]
    fn missing_file_and_unreadable_paths() {
        let s = Scratch::new("kinds");
        let p = PathPolicy::open(false);
        let missing = s.0.join("nope");
        assert_eq!(
            check_start_path(&missing, &p),
            Err(CoreError::PathNotFound(missing.clone()))
        );
        let file = s.0.join("a.txt");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            check_start_path(&file, &p),
            Err(CoreError::InvalidInput(_))
        ));
        // Messages can be shown as they are.
        let text = CoreError::PathNotFound(missing).to_string();
        assert!(text.contains("does not exist"));
    }

    #[test]
    fn system_root_and_everything_in_it_is_refused() {
        let s = Scratch::new("sys");
        let root = s.make("FakeWindows");
        let inner = s.make("FakeWindows/System32/drivers");
        let other = s.make("FakeWindows2");
        let pol = policy(&root, true);
        for bad in [
            root.clone(),
            inner.clone(),
            PathBuf::from(format!("{}{}", root.display(), std::path::MAIN_SEPARATOR)),
            PathBuf::from(root.to_string_lossy().to_uppercase()),
            root.join("System32").join("..").join(""),
            root.join("."),
        ] {
            assert!(
                matches!(
                    check_start_path(&bad, &pol),
                    Err(CoreError::SystemFolderRefused(_))
                ),
                "{} should be refused",
                bad.display()
            );
        }
        // A sibling with the same start is not the system root; a parent is allowed.
        assert!(check_start_path(&other, &pol).is_ok());
        assert!(check_start_path(&s.0, &pol).is_ok());
        // Case matters when the file system is case sensitive (skipped where it is not, because
        // the real-location check then finds the same folder).
        let sensitive = policy(&root, false);
        let upper = PathBuf::from(root.to_string_lossy().to_uppercase());
        if upper != root && !upper.exists() {
            assert!(!matches!(
                check_start_path(&upper, &sensitive),
                Err(CoreError::SystemFolderRefused(_))
            ));
        }
        // The message names the folder and says it is never scanned.
        let msg = check_start_path(&root, &pol).unwrap_err().to_string();
        assert!(msg.contains("never scanned"), "{msg}");
    }

    #[test]
    fn a_link_into_a_protected_folder_is_refused_by_its_real_location() {
        // B1: the check works on the resolved path, also for a start inside a link.
        use crate::core::testutil::{dir_link, LinkGuard};
        let s = Scratch::new("linkprot");
        let root = s.make("disk/FakeWindows");
        s.make("disk/FakeWindows/System32");
        s.make("disk/Users");
        let disk = s.0.join("disk");
        let jump = s.0.join("jump");
        if !dir_link(&jump, &disk) {
            return;
        }
        let _links = LinkGuard(vec![jump.clone()]);
        let pol = policy(&root, true);
        for bad in [jump.join("FakeWindows"), jump.join("FakeWindows/System32")] {
            assert!(
                matches!(
                    check_start_path(&bad, &pol),
                    Err(CoreError::SystemFolderRefused(_))
                ),
                "{} should be refused",
                bad.display()
            );
        }
        // The link to the parent is allowed; it keeps the typed path and knows the real one.
        let ok = check_start_path(&jump, &pol).unwrap();
        assert_eq!(ok.path, jump);
        assert_eq!(ok.resolved, normalize(&fs::canonicalize(&disk).unwrap()));
        let ok = check_start_path(&jump.join("Users"), &pol).unwrap();
        assert!(ok.resolved.ends_with("Users"));
    }

    #[test]
    fn other_protected_folders_are_refused() {
        let s = Scratch::new("prot");
        let bin = s.make("$Recycle.Bin");
        let pol = PathPolicy {
            system_root: None,
            protected: vec![bin.clone()],
            case_insensitive: true,
        };
        assert!(matches!(
            check_start_path(&bin, &pol),
            Err(CoreError::SystemFolderRefused(_))
        ));
        assert!(matches!(
            check_start_path(&s.make("$Recycle.Bin/S-1-5"), &pol),
            Err(CoreError::SystemFolderRefused(_))
        ));
        assert!(check_start_path(&s.0, &pol).is_ok());
    }

    #[test]
    fn a_drive_root_is_a_whole_drive() {
        let pol = PathPolicy::open(cfg!(windows));
        let root = normalize(&std::env::temp_dir())
            .ancestors()
            .last()
            .unwrap()
            .to_path_buf();
        let ok = check_start_path(&root, &pol).unwrap();
        assert!(ok.is_drive_root, "{}", root.display());
    }

    #[test]
    fn real_platform_policy_is_filled() {
        let pol = PathPolicy::from_platform();
        if cfg!(windows) {
            assert!(pol.system_root.is_some());
            assert!(pol.case_insensitive);
        }
    }

    #[cfg(windows)]
    mod windows_only {
        use super::*;

        #[test]
        fn the_real_windows_folder_is_refused_in_every_spelling() {
            let pol = PathPolicy::from_platform();
            let root = pol.system_root.clone().expect("SystemRoot is set");
            let text = root.to_string_lossy().into_owned();
            let spellings = [
                text.clone(),
                text.to_lowercase(),
                text.to_uppercase(),
                format!("{text}\\"),
                format!("{text}/"),
                format!(r"\\?\{text}"),
                format!("{text}\\System32"),
                format!("{text}\\System32\\..\\"),
                format!("\"{text}\""),
            ];
            for s in spellings {
                assert!(
                    matches!(
                        check_start_path(Path::new(&s), &pol),
                        Err(CoreError::SystemFolderRefused(_))
                    ),
                    "{s} should be refused"
                );
            }
            // The drive itself is allowed; the scanner skips the Windows folder inside it.
            let drive = root.ancestors().last().unwrap().to_path_buf();
            let ok = check_start_path(&drive, &pol).unwrap();
            assert!(ok.is_drive_root);
        }

        #[test]
        fn windows_path_forms_compare_equal() {
            assert!(same_path(
                Path::new(r"C:\Data"),
                Path::new(r"c:/data/"),
                true
            ));
            assert!(same_path(
                Path::new(r"\\?\C:\Data"),
                Path::new(r"C:\Data"),
                true
            ));
            assert!(same_path(
                Path::new(r"\\?\UNC\srv\share\x"),
                Path::new(r"\\srv\share\x"),
                true
            ));
            assert!(is_inside(
                Path::new(r"C:\Data\x"),
                Path::new(r"\\?\c:\DATA"),
                true
            ));
            assert!(!is_inside(
                Path::new(r"D:\Data\x"),
                Path::new(r"C:\Data"),
                true
            ));
            assert!(is_root(Path::new(r"C:\")));
            assert!(is_root(Path::new(r"\\srv\share\")));
            assert!(!is_root(Path::new(r"C:\x")));
        }

        #[test]
        fn a_junction_into_the_system_root_is_refused() {
            // No `Scratch` here: its cleanup deletes recursively, and this folder will hold a
            // junction that points into the Windows folder. Only the junction and the empty
            // folder are removed, one level each; if that fails they are left behind.
            let dir =
                std::env::temp_dir().join(format!("folder-lookup-junction-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let pol = PathPolicy::from_platform();
            let root = pol.system_root.clone().unwrap();
            let link = dir.join("jump");
            // `mklink /J` needs no administrator rights. If it fails, the check is skipped.
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&root)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if made {
                assert!(matches!(
                    check_start_path(&link, &pol),
                    Err(CoreError::SystemFolderRefused(_))
                ));
                // `remove_dir` on a junction removes the junction, never what it points to.
                let _ = fs::remove_dir(&link);
            }
            let _ = fs::remove_dir(&dir);
        }
    }
}
