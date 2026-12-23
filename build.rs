//! Puts the program icon and version details into `folder-lookup.exe` (task L6, AC-15.6).
//!
//! Only Windows targets have these resources; every other target does nothing here. The GNU resource
//! compiler `windres` (part of MinGW-w64, or the program named by the `WINDRES` variable) turns a small
//! resource script into an object file that is linked into the program only, not into the library or tests.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICON: &str = "design/logo/export/folder-lookup.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=WINDRES");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        println!("cargo:warning=the program icon and version details are only added by the GNU toolchain build");
        return;
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    // The script and the icon sit side by side in OUT_DIR and are named without folders, so a project
    // path with spaces never reaches windres.
    fs::copy(ICON, out_dir.join("app.ico")).unwrap_or_else(|e| panic!("cannot copy {ICON}: {e}"));
    // Resource id 1: Explorer shows the icon with the lowest id as the program's icon.
    fs::write(
        out_dir.join("icon.rc"),
        format!("1 ICON \"app.ico\"\n{}", version_resource()),
    )
    .expect("cannot write icon.rc");

    let cross = !env::var("HOST").is_ok_and(|host| host.contains("windows"));
    let windres = env::var_os("WINDRES").unwrap_or_else(|| {
        if cross {
            "x86_64-w64-mingw32-windres".into()
        } else {
            "windres".into()
        }
    });
    let format = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "pe-i386",
        _ => "pe-x86-64",
    };
    let mut command = Command::new(&windres);
    if let Some(path) = path_with_own_folder_first(Path::new(&windres)) {
        command.env("PATH", path);
    }
    let status = command
        .current_dir(&out_dir)
        .args(["--target", format, "-O", "coff", "icon.rc", "icon.o"])
        .status()
        .unwrap_or_else(|e| {
            panic!("cannot run {windres:?} (install MinGW-w64 binutils or set WINDRES): {e}")
        });
    assert!(status.success(), "{windres:?} failed: {status}");

    println!(
        "cargo:rustc-link-arg-bins={}",
        out_dir.join("icon.o").display()
    );
}

/// The `VERSIONINFO` block Explorer shows under "Details", with the version of Cargo.toml. Numbers
/// stand for the Windows header constants, so the script includes no header: file type 1 is a program,
/// `040904b0` is US English in Unicode.
fn version_resource() -> String {
    let var = |name: &str| env::var(name).unwrap_or_else(|_| panic!("cargo sets {name}"));
    let numbers = format!(
        "{},{},{},0",
        var("CARGO_PKG_VERSION_MAJOR"),
        var("CARGO_PKG_VERSION_MINOR"),
        var("CARGO_PKG_VERSION_PATCH")
    );
    let version = var("CARGO_PKG_VERSION");
    let strings: String = [
        ("FileDescription", "Folder Lookup"),
        ("FileVersion", version.as_str()),
        ("InternalName", "folder-lookup"),
        ("OriginalFilename", "folder-lookup.exe"),
        ("ProductName", "Folder Lookup"),
        ("ProductVersion", version.as_str()),
    ]
    .iter()
    .map(|(key, value)| format!("      VALUE \"{key}\", \"{value}\"\n"))
    .collect();
    format!(
        "1 VERSIONINFO\nFILEVERSION {numbers}\nPRODUCTVERSION {numbers}\n\
         FILEOS 0x40004\nFILETYPE 0x1\nBEGIN\n  BLOCK \"StringFileInfo\"\n  BEGIN\n    \
         BLOCK \"040904b0\"\n    BEGIN\n{strings}    END\n  END\n  \
         BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x0409, 1200\n  END\nEND\n"
    )
}

/// `windres` runs `gcc` to read the script. When another MinGW folder comes first on PATH (Git for
/// Windows has one), `gcc` loads the wrong libraries and fails, so the folder that holds `windres` is
/// put first for that one process.
fn path_with_own_folder_first(windres: &Path) -> Option<OsString> {
    let path = env::var_os("PATH")?;
    let name = if cfg!(windows) {
        windres.with_extension("exe")
    } else {
        windres.to_path_buf()
    };
    let folder = if name.components().count() > 1 {
        name.parent()?.to_path_buf()
    } else {
        env::split_paths(&path).find(|dir| dir.join(&name).is_file())?
    };
    env::join_paths(std::iter::once(folder).chain(env::split_paths(&path))).ok()
}
