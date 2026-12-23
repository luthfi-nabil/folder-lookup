//! Acceptance test H12, automated part: the elevated health route and the restart stay
//! read-only (AC-14.9, 14.11, 14.16, 14.17, 14.20, 14.21). Nothing here is run elevated and
//! no restart is requested.
//!
//! The source checks read `src` as text: comment lines and the items marked `#[cfg(test)]`
//! are left out, as in `structure.rs`.

mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use common::{hash_tree, product_code, Scratch};
use folder_lookup::core::contract::{ScanKind, ScanMode, StartScreenState};
use folder_lookup::core::restart_state::{from_args, to_args, MARKER};
use folder_lookup::core::settings::ThemeChoice;

fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                walk(&e.path(), out);
            } else if e.path().extension().is_some_and(|x| x == "rs") {
                out.push(e.path());
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files
        .into_iter()
        .filter(|p| !p.ends_with("testutil.rs"))
        .map(|p| {
            let text = fs::read_to_string(&p).unwrap();
            let code = product_code(&text);
            let code: Vec<_> = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect();
            let name = p.strip_prefix(&root).unwrap().to_string_lossy();
            (name.replace('\\', "/"), code.join("\n"))
        })
        .collect()
}

fn source(name: &str) -> String {
    sources()
        .into_iter()
        .find(|(f, _)| f == name)
        .unwrap_or_else(|| panic!("{name} is missing"))
        .1
}

fn words(code: &str) -> impl Iterator<Item = &str> {
    code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

/// The argument number `n` (from 0) of every call of `name(` in `code`.
fn call_args(code: &str, name: &str, n: usize) -> Vec<String> {
    code.match_indices(&format!("{name}("))
        .map(|(at, m)| {
            code[at + m.len()..]
                .split(',')
                .nth(n)
                .unwrap_or("")
                .trim()
                .to_string()
        })
        .collect()
}

#[test]
fn ac_14_9_and_14_17_the_only_device_requests_are_the_allowed_reads() {
    let mut used = BTreeSet::new();
    for (_, code) in sources() {
        used.extend(
            words(&code)
                .filter(|w| {
                    ["IOCTL_", "FSCTL_", "SMART_"]
                        .iter()
                        .any(|p| w.starts_with(p))
                })
                .map(str::to_string),
        );
    }
    let allowed: BTreeSet<String> = [
        "IOCTL_STORAGE_GET_DEVICE_NUMBER",
        "IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS",
        "IOCTL_STORAGE_QUERY_PROPERTY",
        "IOCTL_STORAGE_PREDICT_FAILURE",
        "SMART_RCV_DRIVE_DATA",
        // Reads where a link points (0.1.0).
        "FSCTL_GET_REPARSE_POINT",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(used, allowed);
}

#[test]
fn ac_14_9_no_raw_code_and_no_other_way_to_send_a_request() {
    for (file, code) in sources() {
        for code_arg in call_args(&code, "DeviceIoControl", 1) {
            assert!(
                matches!(
                    code_arg.as_str(),
                    "code"
                        | "IOCTL_STORAGE_QUERY_PROPERTY"
                        | "FSCTL_GET_REPARSE_POINT"
                        | "SMART_RCV_DRIVE_DATA"
                ),
                "{file}: DeviceIoControl with {code_arg}"
            );
        }
        for bad in [
            "NtDeviceIoControlFile",
            "NtFsControlFile",
            "LoadLibrary",
            "GetProcAddress",
            "ATA_PASS_THROUGH",
            "SCSI_PASS_THROUGH",
            "StorageDeviceResetProperty",
            "PropertyExistsQuery",
        ] {
            assert!(!code.contains(bad), "{file} uses {bad}");
        }
    }
    // The one wrapper that takes a code is private and is given allowed constants only.
    let health = source("platform/windows_health.rs");
    assert!(health.contains("fn query(&self") && !health.contains("pub fn query("));
    let codes: Vec<String> = health
        .match_indices(".query(")
        .map(|(at, m)| {
            health[at + m.len()..]
                .split(',')
                .next()
                .unwrap()
                .trim()
                .to_string()
        })
        .collect();
    assert!(!codes.is_empty());
    for c in codes {
        assert!(c.starts_with("IOCTL_"), "query with {c}");
    }
}

#[test]
fn ac_14_17_the_command_list_is_closed_and_holds_one_read() {
    let admin = source("platform/windows_health_admin.rs");
    let list = admin
        .split("enum SmartRead {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert_eq!(words(list).collect::<Vec<_>>(), ["Data"]);
    // The only feature byte is D0h (read data), the only command B0h (SMART).
    assert!(admin.contains("Self::Data => 0xD0"));
    assert!(admin.contains("const ATA_SMART: u8 = 0xB0;"));
    for byte in [
        "0xD1", "0xD2", "0xD3", "0xD4", "0xD5", "0xD6", "0xD7", "0xD8", "0xD9", "0xDA", "0xDB",
    ] {
        assert!(!admin.contains(byte), "feature {byte}");
    }
    // Nothing outside the module can choose what is sent.
    assert!(!admin.contains("pub fn request") && !admin.contains("pub fn transfer"));
    assert!(!admin.contains("pub enum") && !admin.contains("pub(super) enum"));
    assert_eq!(admin.matches("transfer(").count(), 2, "one caller");
    // The request block is 32 bytes: no data buffer goes to the drive.
    assert!(admin.contains("const IN_LEN: usize = 32;"));
}

#[test]
fn ac_14_9_and_14_17_disk_handles_ask_for_no_access_except_the_one_smart_read() {
    let access = |f: &str| call_args(&source(f), "CreateFileW", 1);
    assert_eq!(access("platform/windows_health.rs"), ["0"]);
    assert_eq!(access("platform/windows.rs"), ["0"]);
    assert_eq!(
        access("platform/windows_health_admin.rs"),
        ["GENERIC_READ | GENERIC_WRITE"]
    );
    for (file, code) in sources() {
        if !matches!(
            file.as_str(),
            "platform/windows_health.rs" | "platform/windows_health_admin.rs"
        ) {
            assert!(!code.contains("PhysicalDrive"), "{file} opens a disk");
        }
    }
    // The elevated handle is closed with its owner, at the end of the one command.
    assert!(source("platform/windows_health_admin.rs").contains("let device = Device(handle);"));
}

#[test]
fn ac_14_11_no_drive_serial_number_and_readings_are_not_saved_or_exported() {
    for (file, code) in sources() {
        for w in words(&code) {
            assert!(
                !(w.contains("serial_number")
                    || w.contains("SerialNumber") && w != "VolumeSerialNumber"),
                "{file} uses {w}"
            );
        }
    }
    for file in ["core/export.rs", "core/history.rs", "core/settings.rs"] {
        let code = source(file);
        for bad in ["DriveHealth", "DiskHealth", "HealthEvent", "temperature"] {
            assert!(!code.contains(bad), "{file} holds {bad}");
        }
    }
}

#[test]
fn ac_14_16_one_restart_call_no_shell_and_nothing_saved() {
    for (file, code) in sources() {
        if file != "platform/windows_elevate.rs" {
            assert!(
                !code.contains("ShellExecute") && !code.contains("runas"),
                "{file}"
            );
        }
        for bad in [
            "cmd.exe",
            "powershell",
            "RegSetValue",
            "RegCreateKey",
            "schtasks",
            "RunAsAdministrator",
            "__COMPAT_LAYER",
        ] {
            assert!(!code.contains(bad), "{file} uses {bad}");
        }
    }
    let elevate = source("platform/windows_elevate.rs");
    assert!(elevate.contains("std::env::current_exe()"));
    assert!(
        !source("core/settings.rs").contains("elevat"),
        "no saved setting"
    );
}

#[test]
fn ac_14_8_the_program_never_asks_for_rights_by_itself() {
    let exe = fs::read(env!("CARGO_BIN_EXE_folder-lookup")).unwrap();
    for bad in ["requireAdministrator", "highestAvailable"] {
        assert!(
            !exe.windows(bad.len()).any(|w| w == bad.as_bytes()),
            "the program's manifest holds {bad}"
        );
    }
}

#[test]
fn ac_14_21_no_privilege_is_turned_on_and_scanning_does_not_look_at_elevation() {
    for (file, code) in sources() {
        for bad in [
            "AdjustTokenPrivileges",
            "SeBackupPrivilege",
            "SeRestorePrivilege",
            "LookupPrivilegeValue",
        ] {
            assert!(!code.contains(bad), "{file} uses {bad}");
        }
        if file.starts_with("core/") && !matches!(file.as_str(), "core/health.rs") {
            let scanning = matches!(
                file.as_str(),
                "core/scan_full.rs"
                    | "core/queue.rs"
                    | "core/scope.rs"
                    | "core/modes.rs"
                    | "core/tree.rs"
                    | "core/export.rs"
                    | "core/paths.rs"
            );
            assert!(!(scanning && code.contains("is_elevated")), "{file}");
        }
    }
}

fn state(starts: Vec<PathBuf>, typed: &str) -> StartScreenState {
    StartScreenState {
        starts,
        typed_path: typed.into(),
        kind: ScanKind::Quick,
        mode: ScanMode::Performance,
        include_cloud: true,
        theme: ThemeChoice::Light,
        window_size: Some((1200, 700)),
        previous_data_dir: Some(std::env::temp_dir().join("fl data")),
    }
}

#[test]
fn ac_14_20_the_start_screen_survives_awkward_paths() {
    let base = std::env::temp_dir();
    let long = base.join("a".repeat(100)).join("b".repeat(100));
    let long = long.join("c".repeat(100));
    assert!(long.as_os_str().len() > 260);
    let mut slashes = base.join("trailing").into_os_string();
    slashes.push(std::path::MAIN_SEPARATOR_STR.repeat(2));
    let starts = vec![
        base.join("with several  spaces"),
        base.join("say \"hi\""),
        PathBuf::from(slashes),
        base.join("日本語 Ünï Ω 🗂"),
        long,
    ];
    for s in [
        state(starts, "  typed \"text\" \\"),
        state(Vec::new(), ""),
        state(vec![base.clone()], "--start"),
    ] {
        let back = from_args(&to_args(&s)).expect("a restart");
        assert_eq!(back, s, "same items in the same order");
    }
}

#[test]
fn ac_14_20_bad_arguments_are_ignored_and_no_argument_starts_anything() {
    let args = |l: &[&str]| l.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(from_args(&args(&["--start", "C:\\x"])), None);
    assert_eq!(
        from_args(&args(&["x", MARKER])),
        None,
        "marker must be first"
    );
    let got = from_args(&args(&[
        MARKER,
        "--scan",
        "now",
        "--export",
        "C:\\out.csv",
        "--start",
        "..\\up",
        "--start",
        "C:relative",
        "--window",
        "axb",
        "--theme",
        "--kind",
        "--previous-data",
        "rel",
        "--start",
    ]))
    .unwrap();
    assert!(got.starts.is_empty() && got.typed_path.is_empty());
    assert_eq!(got.window_size, None);
    assert_eq!(got.previous_data_dir, None);
}

/// Gate 7 for 0.1.1: a health reading of this PC (no administrator rights: the test is
/// skipped when elevated) and the restart arguments leave a test tree as it was.
#[test]
fn ac_14_9_read_only_proof_on_a_test_tree() {
    use folder_lookup::core::contract::{HealthEvent, HealthService};
    if folder_lookup::platform::current().is_elevated() {
        eprintln!("skipped: elevated");
        return;
    }
    let tree = Scratch::new("health-ro");
    tree.file("a/one.bin", 4096);
    tree.file("a/b/two 文件.bin", 10_000);
    tree.file("empty", 0);
    tree.dir("c");
    let before = hash_tree(&tree.0);

    let drives = folder_lookup::core::drives::list_drives().unwrap_or_default();
    let count = drives.len();
    let rx = folder_lookup::core::health::health_service().read(drives);
    let mut answered = 0;
    let wait = std::time::Duration::from_secs(30);
    while let HealthEvent::Drive(d) = rx.recv_timeout(wait).expect("ends") {
        answered += 1;
        println!("{}: {}", d.root.display(), d.verdict.label());
    }
    assert_eq!(answered, count);
    let s = state(vec![tree.0.clone()], &tree.0.display().to_string());
    assert_eq!(from_args(&to_args(&s)), Some(s));

    assert_eq!(hash_tree(&tree.0), before);
}
