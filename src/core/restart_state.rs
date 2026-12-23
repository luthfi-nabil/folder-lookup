//! The start screen carried over a restart as administrator (F14, task H9, AC-14.20).
//!
//! The old process writes it as program arguments; the new one reads them as untrusted input.
//! Anything unknown or invalid is ignored. Nothing here can start a scan or an export, and no
//! argument names a place to write to (`plan\specs.md`, "Restart").
//!
//! Format: [`MARKER`] first, then `name value` pairs as two arguments each.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use super::contract::{CoreError, ScanKind, ScanMode, StartScreenState};
use super::settings::{ThemeChoice, WINDOW_RANGE};
use crate::platform;

pub const MARKER: &str = "--restart-state-v1";
/// Longest path or typed text accepted, in bytes of its encoded form.
const MAX_TEXT: usize = 100_000;

/// The arguments for `state`.
pub fn to_args(state: &StartScreenState) -> Vec<OsString> {
    let mut out = vec![OsString::from(MARKER)];
    let mut put = |name: &str, value: OsString| {
        out.push(name.into());
        out.push(value);
    };
    for start in &state.starts {
        put("--start", start.clone().into_os_string());
    }
    put("--typed", state.typed_path.clone().into());
    let kind = match state.kind {
        ScanKind::Quick => "quick",
        ScanKind::Full => "full",
    };
    put("--kind", kind.into());
    let mode = match state.mode {
        ScanMode::Performance => "performance",
        ScanMode::Normal => "normal",
    };
    put("--mode", mode.into());
    put(
        "--cloud",
        if state.include_cloud { "1" } else { "0" }.into(),
    );
    put("--theme", state.theme.as_str().into());
    if let Some((w, h)) = state.window_size {
        put("--window", format!("{w}x{h}").into());
    }
    if let Some(dir) = &state.previous_data_dir {
        put("--previous-data", dir.clone().into_os_string());
    }
    out
}

/// Reads the arguments after the program name. `None` for an ordinary start.
pub fn from_args(args: &[OsString]) -> Option<StartScreenState> {
    if args.first().map(OsString::as_os_str) != Some(OsStr::new(MARKER)) {
        return None;
    }
    let mut state = StartScreenState {
        starts: Vec::new(),
        typed_path: String::new(),
        kind: ScanKind::Full,
        mode: ScanMode::Normal,
        include_cloud: false,
        theme: ThemeChoice::System,
        window_size: None,
        previous_data_dir: None,
    };
    let usable = |v: &OsStr| {
        let bytes = v.as_encoded_bytes();
        !bytes.is_empty() && bytes.len() <= MAX_TEXT && !bytes.contains(&0)
    };
    let absolute = |v: &OsStr| {
        usable(v)
            .then(|| PathBuf::from(v))
            .filter(|p| p.is_absolute())
    };
    let mut rest = args[1..].iter();
    while let Some(name) = rest.next() {
        let Some(name) = name.to_str().filter(|n| n.starts_with("--")) else {
            continue;
        };
        if !matches!(
            name,
            "--start"
                | "--typed"
                | "--kind"
                | "--mode"
                | "--cloud"
                | "--theme"
                | "--window"
                | "--previous-data"
        ) {
            continue;
        }
        let Some(value) = rest.next() else {
            break;
        };
        let text = value.to_str();
        match name {
            "--start" => {
                // No count limit: a cut list would lose chosen folders without a word
                // (AC-14.20). The system already limits the length of the arguments.
                state.starts.extend(absolute(value));
            }
            "--typed" => {
                if let Some(t) = text.filter(|_| usable(value)) {
                    state.typed_path = t.to_owned();
                }
            }
            "--kind" => match text {
                Some("quick") => state.kind = ScanKind::Quick,
                Some("full") => state.kind = ScanKind::Full,
                _ => {}
            },
            "--mode" => match text {
                Some("performance") => state.mode = ScanMode::Performance,
                Some("normal") => state.mode = ScanMode::Normal,
                _ => {}
            },
            "--cloud" => state.include_cloud = text == Some("1"),
            "--theme" => {
                if let Some(t) = text.and_then(ThemeChoice::parse) {
                    state.theme = t;
                }
            }
            "--window" => {
                let dim = |s: &str| s.parse().ok().filter(|n| WINDOW_RANGE.contains(n));
                state.window_size = text
                    .and_then(|t| t.split_once('x'))
                    .and_then(|(w, h)| Some((dim(w)?, dim(h)?)));
            }
            _ => state.previous_data_dir = absolute(value),
        }
    }
    Some(state)
}

/// The state this process was restarted with, if it was.
pub fn from_process_args() -> Option<StartScreenState> {
    from_args(&std::env::args_os().skip(1).collect::<Vec<_>>())
}

/// Restarts the app as administrator, keeping the start screen. Blocks while the Windows
/// prompt is open, so call it off the UI thread. On `Ok` the new app has started and the
/// caller closes itself; on `Err` (for example [`CoreError::ElevationDeclined`]) nothing
/// changed.
pub fn restart_as_administrator(state: &StartScreenState) -> Result<(), CoreError> {
    let p = platform::current();
    let mut state = state.clone();
    state.previous_data_dir = p.app_dirs().map(|d| d.root);
    p.relaunch_elevated(&to_args(&state))
}

/// True when this process keeps its settings somewhere else than the one that restarted: the
/// administrator signed in with another account, and the UI says so.
pub fn uses_other_account(state: &StartScreenState) -> bool {
    let now = platform::current().app_dirs().map(|d| d.root);
    matches!((&state.previous_data_dir, now), (Some(a), Some(b)) if *a != b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn absolute(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    fn state() -> StartScreenState {
        StartScreenState {
            starts: vec![
                absolute("second \"quoted\""),
                absolute("first 文件"),
                absolute(&"long/".repeat(80)),
            ],
            typed_path: "--start".into(),
            kind: ScanKind::Quick,
            mode: ScanMode::Performance,
            include_cloud: true,
            theme: ThemeChoice::Dark,
            window_size: Some((1280, 800)),
            previous_data_dir: Some(absolute("data")),
        }
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_start_screen_comes_back_in_the_same_order() {
        let s = state();
        assert_eq!(from_args(&to_args(&s)), Some(s));
    }

    #[test]
    fn bad_and_unknown_arguments_are_ignored() {
        assert_eq!(from_args(&args(&[])), None);
        assert_eq!(from_args(&args(&["--start", "x"])), None, "no marker");
        let got = from_args(&args(&[
            MARKER,
            "--scan",
            "--export",
            "out.csv",
            "stray",
            "--start",
            "relative/path",
            "--start",
            "",
            "--kind",
            "delete",
            "--mode",
            "turbo",
            "--theme",
            "pink",
            "--window",
            "10x999999",
            "--cloud",
            "yes",
            "--typed",
        ]))
        .unwrap();
        assert!(got.starts.is_empty());
        assert_eq!((got.kind, got.mode), (ScanKind::Full, ScanMode::Normal));
        assert_eq!(got.theme, ThemeChoice::System);
        assert_eq!(got.window_size, None);
        assert!(!got.include_cloud && got.typed_path.is_empty());
    }

    #[test]
    fn no_start_point_is_dropped() {
        let mut s = state();
        s.starts = (0..150).map(|i| absolute(&i.to_string())).collect();
        let got = from_args(&to_args(&s)).unwrap();
        assert_eq!(got.starts, s.starts);
    }
}
