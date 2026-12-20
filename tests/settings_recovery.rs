//! AC-12.2 end to end: `Settings::load()` replaces a damaged file with defaults. This is its own
//! test program with one test, because it points the app-data folder at a scratch folder through
//! an environment variable (the real settings of the user are never touched).
mod common;
use common::Scratch;
use folder_lookup::core::contract::ScanMode;
use folder_lookup::core::settings::{default_path, LoadStatus, Settings};

#[test]
fn ac_12_2_load_replaces_a_damaged_settings_file_with_defaults() {
    let d = Scratch::new("appdata");
    if cfg!(windows) {
        std::env::set_var("APPDATA", &d.0);
    } else {
        std::env::set_var("XDG_CONFIG_HOME", &d.0);
        std::env::set_var("HOME", &d.0);
    }
    let path = default_path().expect("app data folder");
    assert!(
        path.starts_with(&d.0),
        "{path:?} must be inside the scratch folder"
    );
    assert!(path.to_string_lossy().contains("FolderLookup"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"this is not settings {{{").unwrap();
    let (s, st) = Settings::load();
    assert_eq!((s.scan_mode, st), (ScanMode::Normal, LoadStatus::Damaged));
    // The damaged file was replaced: the next load is clean.
    let (s2, st2) = Settings::load();
    assert_eq!((s2, st2), (Settings::default(), LoadStatus::Loaded));
    // Saving and loading through the default location.
    let mine = Settings {
        scan_mode: ScanMode::Performance,
        ..Settings::default()
    };
    mine.save().unwrap();
    assert_eq!(Settings::load(), (mine, LoadStatus::Loaded));
}
