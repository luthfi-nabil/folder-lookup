//! "Open location" (task B13): show a scanned item in the platform's file manager.
//!
//! * The path goes to the file manager as an argument of a program, never inside a shell
//!   string (AC-8.1): Windows `explorer /select,"<path>"`, macOS `open -R <path>`, Linux
//!   `xdg-open <parent folder>`. The command lines are built in the `platform` module.
//! * The app never launches, opens or runs the scanned item (AC-8.2): Explorer only selects
//!   it, Finder only reveals it, and on Linux the item's folder is opened, not the item.
//! * A path that is gone gives a clear message and starts nothing (AC-8.3).

use std::io::ErrorKind;
use std::path::Path;

use super::contract::CoreError;
use crate::platform;

/// Shows `path` in the file manager of this platform.
pub fn open_location(path: &Path) -> Result<(), CoreError> {
    open_location_with(path, |p| platform::current().show_in_file_manager(p))
}

/// Same as [`open_location`] with the launcher given, so tests can run without a window.
pub fn open_location_with(
    path: &Path,
    show: impl FnOnce(&Path) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    if !path.is_absolute() {
        // A relative path could be read as an option by a program; scanned paths are absolute.
        return Err(CoreError::InvalidInput(format!(
            "This location cannot be shown: {}",
            path.display()
        )));
    }
    if platform::current().name() == "windows" && platform::windows_name_cannot_be_shown(path) {
        return Err(CoreError::InvalidInput(format!(
            "Explorer cannot show a name that ends in a dot or a space: {}",
            path.display()
        )));
    }
    check_exists(path)?;
    show(path)
}

/// `Ok` when something is at `path` (a broken link counts: the entry is still there). The
/// target of a link is not followed.
fn check_exists(path: &Path) -> Result<(), CoreError> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(()),
        // The entry exists but its folder is not readable: the file manager may still show it.
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Ok(()),
        Err(_) => Err(CoreError::PathNotFound(path.to_path_buf())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fl-open-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn existing_file_and_folder_are_passed_to_the_launcher_unchanged() {
        let d = temp_dir("ok");
        let f = d.join("a b,c.txt");
        std::fs::write(&f, b"x").unwrap();
        let seen = RefCell::new(Vec::new());
        open_location_with(&f, |p| {
            seen.borrow_mut().push(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        open_location_with(&d, |p| {
            seen.borrow_mut().push(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(*seen.borrow(), vec![f.clone(), d.clone()]);
        // The scanned file was not touched.
        assert_eq!(std::fs::read(&f).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_path_gives_a_clear_error_and_starts_nothing() {
        let d = temp_dir("missing");
        let gone = d.join("deleted.txt");
        let called = RefCell::new(false);
        let err = open_location_with(&gone, |_| {
            *called.borrow_mut() = true;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err, CoreError::PathNotFound(gone.clone()));
        assert!(err.to_string().contains("does not exist"));
        assert!(err.to_string().contains("deleted.txt"));
        assert!(!*called.borrow());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn names_ending_in_a_dot_or_space_are_refused_on_windows_only() {
        let called = RefCell::new(false);
        let path = std::env::temp_dir().join("gone.");
        let r = open_location_with(&path, |_| {
            *called.borrow_mut() = true;
            Ok(())
        });
        if cfg!(windows) {
            assert!(matches!(r, Err(CoreError::InvalidInput(_))));
            assert!(!*called.borrow());
        } else {
            assert!(matches!(r, Err(CoreError::PathNotFound(_))));
        }
    }

    #[test]
    fn relative_path_is_refused() {
        let called = RefCell::new(false);
        let err = open_location_with(Path::new("-R"), |_| {
            *called.borrow_mut() = true;
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)));
        assert!(!*called.borrow());
    }

    #[test]
    fn launcher_errors_are_passed_on() {
        let d = temp_dir("err");
        let err =
            open_location_with(&d, |_| Err(CoreError::Io("no file manager".into()))).unwrap_err();
        assert_eq!(err, CoreError::Io("no file manager".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn launcher_never_receives_the_path_as_a_shell_string() {
        // Metacharacters stay inside the one path value.
        let d = temp_dir("meta");
        let f = d.join("a & b; $(x).txt");
        if std::fs::write(&f, b"").is_err() {
            return; // characters not allowed here
        }
        let seen = RefCell::new(None);
        open_location_with(&f, |p| {
            *seen.borrow_mut() = Some(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.borrow().as_deref(), Some(f.as_path()));
        let _ = std::fs::remove_dir_all(&d);
    }
}
