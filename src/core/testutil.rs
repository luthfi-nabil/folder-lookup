//! Helpers the unit tests of several modules share (test builds only): folder links need
//! platform calls, and they must be removed without touching what they point to.

use std::path::{Path, PathBuf};

/// Makes `link` a link to the folder `target`: a junction on Windows (`mklink /J`, no
/// administrator rights needed) and a symbolic link elsewhere. False when it cannot be made;
/// the test then skips its check.
pub fn dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

/// Removes the link itself (one level, never what it points to).
pub fn remove_dir_link(link: &Path) {
    if std::fs::remove_dir(link).is_err() {
        let _ = std::fs::remove_file(link);
    }
}

/// Removes the folder links it holds when dropped, before the scratch folder is deleted
/// recursively.
#[derive(Default)]
pub struct LinkGuard(pub Vec<PathBuf>);

impl Drop for LinkGuard {
    fn drop(&mut self) {
        for l in &self.0 {
            remove_dir_link(l);
        }
    }
}
