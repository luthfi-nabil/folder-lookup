//! Acceptance test T2/T5: the app is read-only. A generated tree is hashed (names, sizes,
//! modified times AND the content of every file) before and after a full scan, a quick scan,
//! a scan with history, queries, an export (CSV written elsewhere) and "open location" with a
//! stand-in launcher. Criteria AC-8.2, AC-9.6, AGENTS.md gate 7.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::export::CsvExport;
use folder_lookup::core::history::HistoryStore;
use folder_lookup::core::modes::Limits;
use folder_lookup::core::open_location::open_location_with;
use std::sync::{Arc, Mutex};

#[test]
fn the_scanned_tree_is_byte_for_byte_unchanged_after_every_app_action() {
    let s = Scratch::new("ro");
    let out = Scratch::new("elsewhere");
    for d in 0..6 {
        for f in 0..25 {
            s.file(
                &format!("dir{d}/sub{}/file{f}.dat", f % 3),
                100 + d * 997 + f * 31,
            );
        }
    }
    s.file("caf\u{e9}/\u{65e5}\u{672c}.txt", 321);
    s.file("empty-file.bin", 0);
    let orig = s.file("hl/original.bin", 5_000);
    std::fs::create_dir_all(s.path("hl2")).unwrap();
    std::fs::hard_link(&orig, s.path("hl2/linked.bin")).unwrap();
    let _ = make_dir_link(&s.0, &s.path("dir0/loop"));
    let (before, n) = hash_tree(&s.0);
    assert!(n > 150);

    let hist = HistoryStore::new(out.path("history"), cfg!(windows));
    let svc = service_with(
        Arc::new(PlatformReader),
        Vec::new(),
        Limits::default(),
        DriveKind::Ssd,
    )
    .with_history(Some(hist));
    let mut last = None;
    for (kind, mode) in [
        (ScanKind::Full, ScanMode::Performance),
        (ScanKind::Full, ScanMode::Normal),
        (ScanKind::Quick, ScanMode::Normal),
        (ScanKind::Full, ScanMode::Performance), // twice, so that a second version is saved
    ] {
        let ev = collect(&svc.start(request(vec![s.0.clone()], kind, mode)).unwrap());
        assert!(failures(&ev).is_empty());
        last = Some(results(&ev).remove(0));
        assert_eq!(hash_tree(&s.0).0, before, "after {kind:?} {mode:?}");
    }
    let r = last.unwrap();
    // Queries (search, sort, filter) and an export of both scopes, written elsewhere.
    let mut q = QueryRequest::new(0);
    q.search = "file1".into();
    q.sort = SortKey::Size;
    let view = r.source.query(&q, &CancelFlag::new()).unwrap();
    assert!(view.len() > 5);
    let exp = CsvExport::new(Arc::clone(&r.source)).with_app_data_dir(Some(out.path("appdata")));
    for (i, scope) in [ExportScope::WholeScan, ExportScope::WhatISee]
        .into_iter()
        .enumerate()
    {
        exp.export(&ExportRequest {
            scope,
            destination: out.path(&format!("x{i}.csv")),
            query: q.clone(),
        })
        .unwrap();
    }
    // Open location with a launcher that only records what it was given.
    let seen = Mutex::new(Vec::new());
    let target = s.path("dir1/sub0/file0.dat");
    open_location_with(&target, |p| {
        seen.lock().unwrap().push(p.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(seen.lock().unwrap().as_slice(), [target]);
    assert_eq!(
        hash_tree(&s.0).0,
        before,
        "after queries, export and open location"
    );
    assert_eq!(
        hash_tree(&s.0).1,
        n,
        "no file or folder was added or removed"
    );
    // What the app wrote: only the two CSV files and the history folder, all in `elsewhere`.
    let mut written: Vec<String> = std::fs::read_dir(&out.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    written.sort();
    assert_eq!(written, ["history", "x0.csv", "x1.csv"]);
}
