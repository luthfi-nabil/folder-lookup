//! Acceptance tests T2: rules that are checked by reading the source (AC-8.2, AC-9.6, AC-13.1,
//! AGENTS.md: read-only app, no AI, portable code, clean dependencies). Test code in `src`
//! (each item marked `#[cfg(test)]`, and nothing else) is not checked.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

fn sources() -> Vec<(String, String)> {
    // core/testutil.rs is compiled only for tests (declared under cfg(test) in core/mod.rs).
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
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
            let code = common::product_code(&text);
            // Drop comment lines so that documentation does not trigger the checks.
            let code: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            (
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
                code,
            )
        })
        .collect()
}

fn offenders(pattern: &[&str], allowed: &[&str]) -> Vec<String> {
    sources()
        .into_iter()
        .filter(|(f, _)| !allowed.iter().any(|a| f.starts_with(a)))
        .filter_map(|(f, code)| {
            pattern
                .iter()
                .find(|p| code.contains(*p))
                .map(|p| format!("{f}: {p}"))
        })
        .collect()
}

#[test]
fn ac_8_2_only_the_platform_module_starts_programs_and_it_never_runs_a_scanned_file() {
    let bad = offenders(
        &[
            "Command::new",
            "ShellExecute",
            "CreateProcess",
            "xdg_open",
            "open::that",
        ],
        &["platform/"],
    );
    assert!(
        bad.is_empty(),
        "programs started outside platform/: {bad:?}"
    );
    // The Windows reader asks only for list-directory and read-attributes access, never data.
    // One exception (AC-14.17): `SMART_RCV_DRIVE_DATA` on the elevated health route needs a
    // handle with read and write access. Only that one file may name those two rights; it
    // keeps every other forbidden name, and no other file may use them.
    const ADMIN_HEALTH: &str = "platform/windows_health_admin.rs";
    let windows_files: Vec<(String, String)> = sources()
        .into_iter()
        .filter(|(f, _)| f.starts_with("platform/windows"))
        .collect();
    assert!(windows_files.iter().any(|(f, _)| f == ADMIN_HEALTH));
    for (file, code) in &windows_files {
        for forbidden in [
            "GENERIC_READ",
            "GENERIC_WRITE",
            "FILE_READ_DATA",
            "FILE_WRITE_DATA",
            "FILE_APPEND_DATA",
            "DeleteFile",
            "MoveFile",
            "SetFileInformation",
            "SetFileAttributes",
            "SetFileTime",
            "WriteFile",
            "ReadFile",
        ] {
            let allowed =
                file == ADMIN_HEALTH && matches!(forbidden, "GENERIC_READ" | "GENERIC_WRITE");
            assert!(
                allowed || !code.contains(forbidden),
                "{file} uses {forbidden}"
            );
        }
    }
    // No file anywhere else may ask for those rights either.
    let bad = offenders(&["GENERIC_READ", "GENERIC_WRITE"], &[ADMIN_HEALTH]);
    assert!(bad.is_empty(), "read/write access asked for: {bad:?}");
    let win = windows_files
        .into_iter()
        .map(|(_, c)| c)
        .collect::<String>();
    assert!(win.contains("FILE_LIST_DIRECTORY") && win.contains("FILE_READ_ATTRIBUTES"));
}

#[test]
fn ac_9_6_only_export_history_and_settings_write_files() {
    let writes = [
        "fs::write",
        "File::create",
        "remove_file",
        "remove_dir",
        "fs::rename",
        "create_dir",
        "set_permissions",
        "fs::copy",
        "fs::hard_link(",
        "fs::symlink(",
        "symlink_file(",
        "symlink_dir(",
        "write_all",
        "set_len",
        "set_modified",
    ];
    // The demo switch (ui/demo.rs) writes nothing: its report goes to stderr (defect D-1 fixed).
    let bad = offenders(
        &writes,
        &["core/export.rs", "core/history.rs", "core/settings.rs"],
    );
    assert!(
        bad.is_empty(),
        "file writes outside export/history/settings: {bad:?}"
    );
}

#[test]
fn only_history_and_settings_read_file_contents() {
    let reads = [
        "fs::read(",
        "read_to_string",
        "File::open",
        "fs::read_to",
        "BufReader",
        // The other ways to read a file: `File::options()` plus `Read`.
        "File::options",
        "read_to_end",
    ];
    // platform/linux.rs and macos.rs read system files (/proc/mounts, /sys/.../rotational), never
    // scanned files. Explicit allowance: linux.rs reads the mount table `/proc/self/mounts` with
    // `File::options().read(true)` and `Read::read_to_end` (protected_folders).
    let bad = offenders(
        &reads,
        &[
            "core/history.rs",
            "core/settings.rs",
            "platform/linux.rs",
            "platform/macos.rs",
        ],
    );
    assert!(
        bad.is_empty(),
        "file contents read outside history/settings: {bad:?}"
    );
}

#[test]
fn ac_13_1_no_windows_api_outside_the_platform_module() {
    let bad = offenders(
        &[
            "windows_sys",
            "windows::",
            "\\\\?\\",
            "GetFileInformation",
            "kernel32",
            "winapi",
        ],
        &["platform/"],
    );
    assert!(bad.is_empty(), "Windows API use outside platform/: {bad:?}");
    let bad = offenders(
        &["cfg(windows)", "target_os = \"windows\""],
        &["platform/", "core/queue.rs", "core/drives.rs", "ui/"],
    );
    assert!(bad.is_empty(), "unexpected cfg(windows): {bad:?}");
    // Every platform file exists and is compiled by target.
    let m = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform/mod.rs"))
        .unwrap();
    for t in ["windows", "macos", "linux"] {
        assert!(m.contains(t), "platform/{t}");
    }
}

#[test]
fn no_ai_or_network_dependencies() {
    let toml =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).unwrap();
    let lock =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock")).unwrap();
    let deps: Vec<&str> = toml
        .lines()
        .skip_while(|l| !l.starts_with("[dependencies]"))
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split('=').next().map(str::trim))
        .filter(|n| !n.is_empty() && !n.starts_with('#'))
        .collect();
    assert_eq!(
        deps,
        ["iced", "rfd"],
        "direct dependencies changed: review them for AI or network use"
    );
    for bad in [
        "name = \"candle",
        "name = \"tch\"",
        "name = \"ort\"",
        "name = \"onnx",
        "name = \"llm",
        "name = \"openai",
        "name = \"async-openai",
        "name = \"reqwest\"",
        "name = \"hyper\"",
        "name = \"ureq\"",
        "name = \"tflite",
        "name = \"burn\"",
        "name = \"tract",
    ] {
        assert!(!lock.contains(bad), "dependency {bad} found in Cargo.lock");
    }
}

/// Review finding M1: the source checks must see product code written after a test-only item.
#[test]
fn source_checks_leave_out_test_items_only() {
    let src = r##"
fn a() {}
#[cfg(test)]
fn hidden_one() { let _ = "}"; }
fn b<'x>(_: &'x str) -> [char; 2] { ['{', '\''] } // #[cfg(test)] {
const C: &str = r#"#[cfg(test)] mod no {"#;
#[cfg(test)]
use hidden::two;
#[cfg(all(test, windows))]
#[allow(unused)]
mod hidden_three {
    /* } */
    fn f(_: [u8; 2]) { b"\"}"; }
}
fn last() {}
"##;
    let code = common::product_code(src);
    for kept in ["fn a()", "fn b<'x>", "const C", "mod no {", "fn last()"] {
        assert!(code.contains(kept), "{kept} is gone:\n{code}");
    }
    assert!(!code.contains("hidden"), "{code}");

    // The two files M1 named: what follows their test-only methods is checked now.
    let all = sources();
    let of = |name: &str| &all.iter().find(|(f, _)| f == name).unwrap().1;
    assert!(of("ui/start.rs").contains("fn health_reading"));
    assert!(of("ui/dialogs.rs").matches("fn ").count() > 20);
    assert!(all.iter().all(|(_, c)| !c.contains("mod tests")));
}
