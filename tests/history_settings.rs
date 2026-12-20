//! Acceptance tests T2: history (AC-10.1 to 10.3) and settings (AC-4.6, 7.5, 12.1, 12.2).
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::history::HistoryStore;
use folder_lookup::core::modes::Limits;
use folder_lookup::core::settings::{LoadStatus, SavedSizeFilter, Settings, ThemeChoice};
use std::sync::Arc;

fn svc_with_history(h: &std::path::Path) -> folder_lookup::core::queue::RealScanService {
    service_with(
        Arc::new(PlatformReader),
        Vec::new(),
        Limits::default(),
        DriveKind::Ssd,
    )
    .with_history(Some(HistoryStore::new(h.to_path_buf(), cfg!(windows))))
}

fn run(
    svc: &folder_lookup::core::queue::RealScanService,
    p: &std::path::Path,
    kind: ScanKind,
    mode: ScanMode,
) -> Vec<ScanEvent> {
    collect(
        &svc.start(request(vec![p.to_path_buf()], kind, mode))
            .unwrap(),
    )
}

#[test]
fn ac_10_1_only_complete_full_scans_are_saved_and_three_versions_are_kept() {
    let s = Scratch::new("tree");
    let h = Scratch::new("hist");
    let hist = HistoryStore::new(h.0.clone(), cfg!(windows));
    let svc = svc_with_history(&h.0);
    s.file("keep.bin", 1_000);
    for round in 1..=4u64 {
        s.file(&format!("added{round}.bin"), 100 * round as usize);
        run(&svc, &s.0, ScanKind::Full, ScanMode::Performance);
        let v = hist.versions(&s.0).unwrap();
        assert_eq!(v.len(), round.min(3) as usize, "after scan {round}");
    }
    let v = hist.versions(&s.0).unwrap();
    let ids: Vec<u64> = v.iter().map(|x| x.id).collect();
    assert_eq!(
        ids,
        [4, 3, 2],
        "newest first; the fourth replaced the oldest (id 1)"
    );
    // Quick scans and partial scans (cancel is covered by the unit tests; the item limit here)
    // are not saved.
    run(&svc, &s.0, ScanKind::Quick, ScanMode::Normal);
    let limited = service_with(
        Arc::new(PlatformReader),
        Vec::new(),
        Limits {
            item_limit: 2,
            notice_items: 1,
            ..Limits::default()
        },
        DriveKind::Ssd,
    )
    .with_history(Some(HistoryStore::new(h.0.clone(), cfg!(windows))));
    let ev = run(&limited, &s.0, ScanKind::Full, ScanMode::Normal);
    assert_eq!(
        results(&ev)[0].summary.state,
        ResultState::Partial(PartialReason::NormalModeLimit)
    );
    assert_eq!(
        hist.versions(&s.0)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect::<Vec<_>>(),
        [4, 3, 2]
    );
    // Another path has its own versions.
    let other = Scratch::new("other");
    other.file("x.bin", 5);
    run(&svc, &other.0, ScanKind::Full, ScanMode::Performance);
    assert_eq!(hist.versions(&other.0).unwrap().len(), 1);
    assert_eq!(hist.versions(&s.0).unwrap().len(), 3);
}

#[test]
fn ac_10_2_and_10_3_compare_reports_changed_new_and_removed_from_disk() {
    let s = Scratch::new("tree");
    let h = Scratch::new("hist");
    let svc = svc_with_history(&h.0);
    s.file("same.bin", 100);
    s.file("grow.bin", 1_000);
    s.file("gone/old.bin", 2_000);
    run(&svc, &s.0, ScanKind::Full, ScanMode::Performance);
    std::fs::remove_dir_all(s.path("gone")).unwrap();
    s.file("grow.bin", 5_000);
    s.file("fresh/new.bin", 300);
    run(&svc, &s.0, ScanKind::Full, ScanMode::Performance);
    let hist = HistoryStore::new(h.0.clone(), cfg!(windows));
    let v = hist.versions(&s.0).unwrap();
    assert_eq!(v.len(), 2);
    let cmp = hist
        .compare(&CompareRequest {
            path: s.0.clone(),
            older: v[1].id,
            newer: v[0].id,
        })
        .unwrap();
    let row = |name: &str| {
        cmp.rows
            .iter()
            .find(|r| r.path.ends_with(name))
            .unwrap_or_else(|| panic!("{name} missing: {:?}", cmp.rows))
    };
    let g = row("grow.bin");
    assert_eq!(
        (g.change, g.old_size, g.new_size, g.delta),
        (ChangeKind::Changed, Some(1_000), Some(5_000), 4_000)
    );
    // A new or removed folder is one row with its whole size (its files are not listed again).
    let n = row("fresh");
    assert_eq!(
        (n.change, n.kind, n.old_size, n.new_size),
        (ChangeKind::New, NodeKind::Folder, None, Some(300))
    );
    let o = row("gone");
    assert_eq!(
        (o.change, o.kind, o.old_size, o.new_size, o.delta),
        (
            ChangeKind::Removed,
            NodeKind::Folder,
            Some(2_000),
            None,
            -2_000
        )
    );
    assert!(
        !cmp.rows.iter().any(|r| r.path.ends_with("same.bin")),
        "unchanged items are not listed"
    );
    assert_eq!(cmp.total_delta, 4_000 + 300 - 2_000);
    // Fewer than two versions, and two equal ids, are an error not a crash.
    assert_eq!(
        hist.compare(&CompareRequest {
            path: s.0.clone(),
            older: v[0].id,
            newer: v[0].id
        }),
        Err(CoreError::NeedTwoVersions)
    );
    let lone = Scratch::new("lone");
    lone.file("a", 1);
    run(&svc, &lone.0, ScanKind::Full, ScanMode::Performance);
    let one = hist.versions(&lone.0).unwrap();
    assert_eq!(
        hist.compare(&CompareRequest {
            path: lone.0.clone(),
            older: one[0].id,
            newer: one[0].id
        }),
        Err(CoreError::NeedTwoVersions)
    );
    // A saved version that was damaged on disk is reported, not fatal.
    let bad = std::fs::read_dir(&h.0)
        .unwrap()
        .filter_map(Result::ok)
        .find(|e| e.path().extension().is_some_and(|x| x == "flh"));
    if let Some(b) = bad {
        let mut bytes = std::fs::read(b.path()).unwrap();
        bytes.truncate(bytes.len() / 2);
        std::fs::write(b.path(), bytes).unwrap();
        let _ = hist.versions(&s.0); // must not panic
        let _ = hist.compare(&CompareRequest {
            path: s.0.clone(),
            older: v[1].id,
            newer: v[0].id,
        });
    }
}

#[test]
fn ac_4_6_7_5_12_1_settings_round_trip_and_ac_12_2_a_damaged_file_gives_defaults() {
    let d = Scratch::new("settings");
    let f = d.path("FolderLookup/settings.json");
    let want = Settings {
        scan_mode: ScanMode::Performance,
        size_filter: SavedSizeFilter {
            min_text: "1.5".into(),
            min_unit: SizeUnit::GB,
            max_text: "20".into(),
            max_unit: SizeUnit::GB,
        },
        last_start_path: Some(d.path("some folder/\u{65e5}\u{672c}")),
        window_size: Some((1280, 800)),
        theme: ThemeChoice::Dark,
    };
    want.save_to(&f).unwrap();
    assert_eq!(Settings::load_from(&f), (want.clone(), LoadStatus::Loaded));
    assert!(
        std::fs::metadata(&f).unwrap().len() < 4_096,
        "settings are small"
    );
    // Defaults when nothing was saved.
    let (def, st) = Settings::load_from(&d.path("none.json"));
    assert_eq!((def.scan_mode, st), (ScanMode::Normal, LoadStatus::Missing));
    // Damaged files in several ways: defaults, no panic, no error.
    let garbage: [&[u8]; 6] = [
        b"",
        b"{{{ not json",
        b"\x00\xff\xfe\x01binary",
        b"[1,2,3]",
        b"{\"scan_mode\": ",
        &[0xEF, 0xBB, 0xBF, b'{'],
    ];
    for g in garbage {
        std::fs::write(&f, g).unwrap();
        let (s, st) = Settings::load_from(&f);
        assert_eq!(s, Settings::default(), "{g:?}");
        assert!(
            matches!(st, LoadStatus::Damaged | LoadStatus::Repaired),
            "{g:?} -> {st:?}"
        );
    }
    // A huge file is damage too, and one bad value does not lose the others.
    std::fs::write(&f, vec![b' '; 5_000_000]).unwrap();
    assert_eq!(Settings::load_from(&f).0, Settings::default());
    std::fs::write(
        &f,
        br#"{"version":1,"scan_mode":"performance","theme":"purple","window_size":[10,10]}"#,
    )
    .unwrap();
    let (s, st) = Settings::load_from(&f);
    assert_eq!(
        (s.scan_mode, st),
        (ScanMode::Performance, LoadStatus::Repaired)
    );
    assert_eq!(s.theme, ThemeChoice::System);
    assert_eq!(s.window_size, None);
}
