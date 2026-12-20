//! Acceptance tests T2: normal-mode limits, memory limits, thread plans, big folders.
//! Criteria: AC-4.3, 4.3a, 4.3b, 4.5, memory rules of `plan\specs.md`, 100,000 files in one folder.
//! A virtual file system is used (no disk), so 600,000 entries take seconds, not minutes.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::modes::{plan, Limits};
use folder_lookup::core::tree::{FinishInfo, NewEntry, ScanTree};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn virtual_service(
    bases: Vec<PathBuf>,
    folders: usize,
    files: usize,
    limits: Limits,
) -> folder_lookup::core::queue::RealScanService {
    service_with(
        Arc::new(VirtualReader {
            bases,
            folders,
            files,
            size: 1_000,
        }),
        Vec::new(),
        limits,
        DriveKind::Ssd,
    )
}

fn notices(ev: &[ScanEvent]) -> Vec<ScanNotice> {
    ev.iter()
        .filter_map(|e| {
            if let ScanEvent::Notice { notice, .. } = e {
                Some(notice.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn the_documented_limits_are_the_specified_numbers() {
    assert_eq!(NORMAL_MODE_ITEM_LIMIT, 500_000);
    assert_eq!(NORMAL_MODE_NOTICE_ITEMS, 200_000);
    assert_eq!(MEMORY_WARNING_BYTES, 2 * 1024 * 1024 * 1024);
    assert_eq!(MEMORY_HARD_CAP_BYTES, 4 * 1024 * 1024 * 1024);
    assert_eq!(KEPT_VERSIONS, 3);
    assert_eq!(PROGRESS_INTERVAL, Duration::from_millis(100));
    assert_eq!(MAX_DEPTH, 1024);
}

#[test]
fn ac_4_3a_notice_at_200_000_and_clean_stop_at_500_000_in_normal_mode() {
    let s = Scratch::new("limit");
    // 600 folders x 1,000 files = 600,601 items, more than the limit.
    let svc = virtual_service(vec![s.0.clone()], 600, 1_000, Limits::default());
    let ev = collect(
        &svc.start(request(vec![s.0.clone()], ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    let r = &results(&ev)[0];
    assert_eq!(
        r.summary.state,
        ResultState::Partial(PartialReason::NormalModeLimit)
    );
    assert_eq!(
        PartialReason::NormalModeLimit.label(),
        "partial: normal mode limit"
    );
    // The root folder itself is not counted toward the limit (items below it are).
    let items = r.summary.file_count + r.summary.folder_count - 1;
    assert!(
        (200_000..=500_000).contains(&items),
        "kept what it found, at most 500,000: {items}"
    );
    let n = notices(&ev);
    let near: Vec<_> = n
        .iter()
        .filter(|x| matches!(x, ScanNotice::NearNormalLimit { .. }))
        .collect();
    assert_eq!(near.len(), 1, "one 'limit is near' notice");
    if let ScanNotice::NearNormalLimit { items, limit } = near[0] {
        assert!(*items >= 200_000 && *items < 500_000 && *limit == 500_000);
    }
    assert!(r.source.node(0).is_some() && !find(&r.source, "d0").is_empty());
}

#[test]
fn ac_4_3b_performance_mode_and_quick_scans_have_no_limit() {
    let s = Scratch::new("nolimit");
    let svc = virtual_service(vec![s.0.clone()], 600, 1_000, Limits::default());
    for (kind, mode) in [
        (ScanKind::Full, ScanMode::Performance),
        (ScanKind::Quick, ScanMode::Normal),
    ] {
        let ev = collect(&svc.start(request(vec![s.0.clone()], kind, mode)).unwrap());
        let r = &results(&ev)[0];
        assert_eq!(r.summary.state, ResultState::Complete, "{kind:?} {mode:?}");
        assert_eq!(r.summary.file_count, 600_000);
        assert!(notices(&ev).is_empty(), "no notice without a limit");
    }
}

#[test]
fn ac_4_3b_the_limit_is_counted_separately_for_each_queued_item() {
    let a = Scratch::new("qa");
    let b = Scratch::new("qb");
    // 300,301 items each; together 600,602, more than 500,000, but each is under the limit.
    let svc = virtual_service(
        vec![a.0.clone(), b.0.clone()],
        300,
        1_000,
        Limits::default(),
    );
    let ev = collect(
        &svc.start(request(
            vec![a.0.clone(), b.0.clone()],
            ScanKind::Full,
            ScanMode::Normal,
        ))
        .unwrap(),
    );
    let r = results(&ev);
    assert_eq!(r.len(), 2);
    for x in &r {
        assert_eq!(x.summary.state, ResultState::Complete);
        assert_eq!(x.summary.file_count, 300_000);
    }
    // The notice (200,000) is shown once per item.
    let near = notices(&ev)
        .iter()
        .filter(|n| matches!(n, ScanNotice::NearNormalLimit { .. }))
        .count();
    assert_eq!(near, 2);
}

#[test]
fn an_exact_limit_is_complete_and_one_more_is_partial() {
    let s = Scratch::new("exact");
    let limits = Limits {
        item_limit: 1_001,
        notice_items: 500,
        ..Limits::default()
    };
    // one folder holding 1,000 files + the root = 1,001 items
    let svc = virtual_service(vec![s.0.clone()], 0, 1_000, limits);
    let ev = collect(
        &svc.start(request(vec![s.0.clone()], ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    // Whether the root counts toward the limit is the core's rule; report what it does.
    let st = results(&ev)[0].summary.state;
    let svc2 = virtual_service(vec![s.0.clone()], 0, 1_002, limits);
    let ev2 = collect(
        &svc2
            .start(request(vec![s.0.clone()], ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    assert_eq!(
        results(&ev2)[0].summary.state,
        ResultState::Partial(PartialReason::NormalModeLimit)
    );
    assert_eq!(
        st,
        ResultState::Complete,
        "exactly at the limit is not partial"
    );
}

#[test]
fn memory_warning_then_clean_stop_at_small_configured_limits_standing_in_for_2_and_4_gb() {
    let s = Scratch::new("mem");
    // 200 folders x 500 files. Warning at 300 KB, cap at 3 MB (tree needs about 6 MB).
    let limits = Limits {
        memory_warning: 300_000,
        memory_cap: 3_000_000,
        ..Limits::default()
    };
    let svc = virtual_service(vec![s.0.clone()], 200, 500, limits);
    let ev = collect(
        &svc.start(request(
            vec![s.0.clone()],
            ScanKind::Full,
            ScanMode::Performance,
        ))
        .unwrap(),
    );
    let warns = notices(&ev)
        .iter()
        .filter(|n| matches!(n, ScanNotice::MemoryWarning { .. }))
        .count();
    assert_eq!(warns, 1, "the warning is shown once");
    let r = &results(&ev)[0];
    assert_eq!(
        r.summary.state,
        ResultState::Partial(PartialReason::MemoryLimit)
    );
    assert_eq!(PartialReason::MemoryLimit.label(), "partial: memory limit");
    assert!(
        r.summary.file_count > 0 && r.summary.file_count < 100_000,
        "kept the part found"
    );
    assert!(
        r.source.memory_bytes() < 3_000_000 * 3,
        "stays near the cap: {}",
        r.source.memory_bytes()
    );
    // A scan under both limits has neither.
    let ok = virtual_service(vec![s.0.clone()], 2, 10, limits);
    let ev = collect(
        &ok.start(request(
            vec![s.0.clone()],
            ScanKind::Full,
            ScanMode::Performance,
        ))
        .unwrap(),
    );
    assert!(notices(&ev).is_empty());
    assert_eq!(results(&ev)[0].summary.state, ResultState::Complete);
}

#[test]
fn ac_4_3_and_4_5_thread_counts_follow_the_cores_and_the_drive() {
    let l = Limits::default();
    let t = |mode, drive, cores| plan(mode, ScanKind::Full, drive, cores, &l);
    // Normal mode: a quarter of the cores, never more than 4, at least 1, background priority.
    assert_eq!(t(ScanMode::Normal, DriveKind::Ssd, 12).threads, 3);
    assert_eq!(t(ScanMode::Normal, DriveKind::Ssd, 64).threads, 4);
    assert_eq!(t(ScanMode::Normal, DriveKind::Ssd, 4).threads, 1);
    assert_eq!(t(ScanMode::Normal, DriveKind::Ssd, 1).threads, 1);
    assert!(t(ScanMode::Normal, DriveKind::Ssd, 12).background);
    assert_eq!(
        t(ScanMode::Normal, DriveKind::Ssd, 12).item_limit,
        Some(500_000)
    );
    // Performance mode: every core on an SSD, few threads on an HDD or unknown drive.
    assert_eq!(t(ScanMode::Performance, DriveKind::Ssd, 12).threads, 12);
    assert!(t(ScanMode::Performance, DriveKind::Hdd, 12).threads <= 2);
    assert!(t(ScanMode::Performance, DriveKind::Unknown, 12).threads <= 2);
    assert!(!t(ScanMode::Performance, DriveKind::Ssd, 12).background);
    assert_eq!(
        t(ScanMode::Performance, DriveKind::Ssd, 12).item_limit,
        None
    );
    // A tiny core count with a supplied number: one thread, never zero.
    assert_eq!(t(ScanMode::Normal, DriveKind::Hdd, 0).threads, 1);
}

#[test]
fn edge_one_folder_with_100_000_files_is_scanned_and_searchable() {
    let s = Scratch::new("many");
    let svc = virtual_service(vec![s.0.clone()], 0, 100_000, Limits::default());
    let ev = collect(
        &svc.start(request(vec![s.0.clone()], ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    let r = &results(&ev)[0];
    assert_eq!(r.summary.state, ResultState::Complete);
    assert_eq!(
        (r.summary.file_count, r.summary.total_size),
        (100_000, 100_000_000)
    );
    assert_eq!(find_one(&r.source, "f99999").size, 1_000);
}

#[test]
fn memory_per_entry_for_one_million_entries_is_small() {
    let mut t = ScanTree::new(
        PathBuf::from("Mem"),
        ScanKind::Full,
        ScanMode::Performance,
        false,
        None,
        1_000_100,
    );
    let names: Vec<OsString> = (0..1000)
        .map(|i| OsString::from(format!("folder{i:04}")))
        .collect();
    let tops: Vec<NewEntry<'_>> = names.iter().map(|n| NewEntry::folder(n, Some(1))).collect();
    let r = t.add_children(0, &tops).unwrap();
    let files: Vec<OsString> = (0..1000)
        .map(|i| OsString::from(format!("file-number-{i:06}.dat")))
        .collect();
    for id in r {
        let kids: Vec<NewEntry<'_>> = files
            .iter()
            .map(|n| NewEntry::file(n, 1234, 4096, Some(1_700_000_000)))
            .collect();
        t.add_children(id, &kids).unwrap();
    }
    t.finish(FinishInfo::complete(Duration::from_secs(1)));
    t.shrink();
    let n = t.len() as u64;
    assert!(n >= 1_001_000);
    let per = t.memory_bytes() / n;
    println!(
        "MEMORY: {} entries, {} bytes, {} bytes per entry",
        n,
        t.memory_bytes(),
        per
    );
    assert!(per < 100, "bytes per entry: {per}");
    assert!(
        t.memory_bytes() < 2 * 1024 * 1024 * 1024,
        "far below the 2 GB warning"
    );
}
