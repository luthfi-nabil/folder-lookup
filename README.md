# Folder Lookup (code)

Folder Lookup is a desktop app that shows how much space each folder and file uses. You pick a drive or a folder, the app scans it, and you browse the result as a tree. You can search, sort and filter the result, open an item in Explorer, export the result to CSV, and compare two earlier scans of the same folder.

**Version 0.1.0** (first version, release candidate; the version in `Cargo.toml` is 0.1.0). See `CHANGELOG.md` for what changed and `..\docs\release-notes.md` for what is not verified yet.

## What is in 0.1.0

- Drive picker, folder picker and pasted path, with a queue of scans.
- Quick scan (approximate sizes, metadata walk, no administrator prompt) and full scan (exact sizes, hard links counted once).
- Performance and normal mode, with SSD/HDD detection. Normal mode stops a full scan at 500,000 items per queue item. Memory warning at 2 GB, clean stop at 4 GB.
- Scope rules: the Windows folder is never scanned, cloud folders are skipped unless chosen, links are listed and not followed.
- Tree results with search, sort and size filter; flat list while searching or filtering.
- Show in file manager, CSV export ("What I see" or "Whole scan"), history of 3 versions per path with compare, settings restored on start.
- Light and dark theme, two cancel buttons, alerts for a disconnected drive.
- Portable zip and per-user installer through `scripts\package.ps1`.

Deferred to 1.1: the administrator / file-table quick scan (AC-2.1, AC-2.2).

Core is written in Rust. The user interface is written in Iced.

## Read-only promise

The app only reads size, location and similar information. It never deletes, moves, renames or changes your files or folders. It never opens or runs a scanned file.

It writes only two kinds of file:

1. A CSV export, to a place you choose. The app refuses a place inside a scanned folder. After a scan of a whole drive, it allows a place on that drive after showing a notice.
2. Its own small files in the app data folder, `%APPDATA%\FolderLookup\`: the settings file and the scan history (up to 3 versions per path).

Tests check this, including a hash of every name, size, time and file content in a test tree before and after each action (`app\tests\readonly.rs`).

## Platform status

| Platform | Status |
|---|---|
| Windows 11, x64 | Built and tested on one PC (see `..\docs\release-notes.md`). |
| Windows 10, x64 | Targeted. Not tested. |
| macOS | Code prepared. Not compiled (the Rust target was not installed) and not run. |
| Linux | Code prepared. `cargo check` passes for `x86_64-unknown-linux-gnu`. Not run. The Linux test suite was not run. |

v1 ships for Windows. macOS and Linux code is included so that a later build needs only small additions.

## Build and run

Tested setup:

- Windows 11, x64
- Rust 1.89.0, `stable-x86_64-pc-windows-gnu`
- A C linker for that toolchain: `gcc` from MSYS2 (`C:\msys64\mingw64\bin`)
- Git

Commands (PowerShell):

```powershell
cd D:\Koding\FolderSizeLookup\app
cargo run                              # development build
cargo build --release
.\target\release\folder-lookup.exe     # release build
```

Start the app normally, not as administrator. Use the release build for anything that measures speed.

`Cargo.lock` pins `ordered-float` to 5.0.0, because newer versions need Rust 1.90.

The Git repository in this folder was created with `git init`. Nothing is committed by the agents. You commit.

## Run the tests

Run from `app\`:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release                  # must show no warnings
```

The speed and memory tests are marked as ignored, so `cargo test` stays quick. Run them one at a time, with nothing else busy:

```powershell
cargo test --release -- --ignored --test-threads=1
```

Some ignored tests write to the real history folder. Point `APPDATA` at a scratch folder before running them (see the Tester's note D-2 in `..\Progress\tester-2026-12-19.md`).

Last recorded run (Tester, T2 acceptance run): `cargo test --no-fail-fast` finished with 0 failures. The counts were 189 core library tests, 65 UI tests and 48 integration tests, with 3 library tests and 3 timing tests ignored. `cargo check` passes for Linux. macOS was not checked.

## Test tree

`scripts\make-test-tree.ps1` creates a test tree below a folder you give with `-Root`. The root must be new or empty, outside this repository, and not a drive root. It writes `expected.json` with the expected totals. See `..\plan\build-and-run.md` for the commands and the cleanup steps.

`scripts\make-test-tree.sh` does the same for macOS and Linux (bash).

## Package

Run only for a version that has passed the tests and review:

```powershell
cd D:\Koding\FolderSizeLookup\app
powershell -ExecutionPolicy Bypass -File .\scripts\package.ps1
```

The script runs the quality gates, then writes to `dist\`:

- `FolderLookup-<version>-x64-portable.zip`
- `FolderLookup-<version>-x64-setup.exe`, if Inno Setup 6 is installed (the script looks for `ISCC.exe`)
- `SHA256SUMS.txt`

`dist\` and `target\` are not committed.

## Folder layout

```
app\
  Cargo.toml              package definition and dependencies
  Cargo.lock
  .gitignore
  README.md               this file
  src\
    main.rs               program entry point (window setup)
    lib.rs                library root used by the tests
    core\                 scanning, sizes, search and sort, export, history, settings
                          (no Iced here)
    platform\             everything that is specific to an operating system
                          (windows.rs, windows_fs.rs, macos.rs, linux.rs, std_fs.rs)
    ui\                   Iced screens: start, progress, results, compare, dialogs,
                          filter bar, theme; demo.rs is a developer switch
  tests\                  integration tests (common\ holds shared helpers)
  design\                 HTML mockups, one file per screen (reference only)
  scripts\                package.ps1, installer.iss, make-test-tree.ps1 and .sh
  dist\                   packaging output (not committed; created by package.ps1)
  target\                 build output (not committed)
```

Rules for the code are in `..\AGENTS.md`. The acceptance criteria are in `..\plan\features.md`, the limits in `..\plan\specs.md`.

## Developer notes

- `cargo run` starts the app with the real scanner.
- `FOLDER_LOOKUP_DEMO` set (for example `entries=1000000,theme=dark,kind=quick,open=1`) starts the app on fake data instead. Nothing on disk is scanned, and no settings are read or written. This is a developer switch. The demo writes no file; its benchmark report goes to stderr.
- `FOLDER_LOOKUP_TRACE=1` prints query times.
