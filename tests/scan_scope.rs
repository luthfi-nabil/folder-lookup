//! Acceptance tests T2: full scan, scope rules, links, names, access, changes, cancel.
//! Criteria: AC-1.3/1.4, 2.3-2.5, 3.1-3.5, 5.1-5.6, 6.4 and the edge cases of `plan\specs.md`.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::modes::Limits;
use folder_lookup::platform::{self, DirReader, FileIdentity, RawEntry};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn opts(kind: ScanKind, mode: ScanMode) -> ScanOptions {
    ScanOptions::new(kind, mode)
}

/// A tree like the one `make-test-tree.ps1` makes: FakeWindows, FakeOneDrive, program folders.
fn fake_machine() -> Scratch {
    let s = Scratch::new("machine");
    s.file("FakeWindows/System32/big.dll", 40_000);
    s.file("FakeWindows/WinSxS/x/y.bin", 10_000);
    s.file("FakeOneDrive/doc.txt", 7_000);
    s.file("Users/me/notes.txt", 100);
    s.file("Program Files/App/app.exe", 2_000);
    s.file("Program Files (x86)/Old/old.exe", 3_000);
    s.file("ProgramData/Vendor/data.db", 4_000);
    s.file("$Recycle.Bin/S-1/junk.bin", 5_000);
    s.file("System Volume Information/tracking.log", 6_000);
    s
}

#[test]
fn ac_3_1_sizes_counts_and_dates_are_exact() {
    let s = Scratch::new("exact");
    let sizes = [0usize, 1, 100, 4095, 4096, 4097, 65_536, 1_000_000];
    for (i, n) in sizes.iter().enumerate() {
        s.file(&format!("a/b/f{i}.bin"), *n);
    }
    s.dir("empty");
    let r = full(&s.0);
    let sum = r.summary;
    assert_eq!(sum.total_size, sizes.iter().sum::<usize>() as u64);
    assert_eq!(sum.file_count, sizes.len() as u64);
    assert_eq!(sum.folder_count, 3 + 1, "a, a/b, empty and the root");
    assert!(sum.total_allocated >= sum.total_size);
    assert_eq!(sum.state, ResultState::Complete);
    assert!(!sum.approximate);
    let f = find_one(&r.source, "f7.bin");
    assert_eq!((f.size, f.kind), (1_000_000, NodeKind::File));
    assert!(f.allocated >= 1_000_000 && f.modified.is_some());
    let b = find_one(&r.source, "b");
    assert_eq!(b.item_count, sizes.len() as u64);
    assert_eq!(b.size, sum.total_size);
}

#[test]
fn ac_3_2_a_hard_linked_file_is_counted_once() {
    let s = Scratch::new("hard");
    let orig = s.file("one/original.dat", 16_384);
    std::fs::create_dir_all(s.path("two")).unwrap();
    std::fs::hard_link(&orig, s.path("two/linked.dat")).unwrap();
    s.file("plain.dat", 1_000);
    let r = full(&s.0);
    assert_eq!(r.summary.total_size, 16_384 + 1_000, "the 16 KB file once");
    let names = [
        find_one(&r.source, "original.dat"),
        find_one(&r.source, "linked.dat"),
    ];
    let counted = names.iter().filter(|n| n.size > 0).count();
    assert_eq!(counted, 1, "exactly one of the two names carries the size");
}

/// Wraps the platform reader and runs `hook` before each listing.
struct HookReader<F: Fn(&Path, usize) + Send + Sync> {
    hook: F,
    calls: AtomicUsize,
}
impl<F: Fn(&Path, usize) + Send + Sync> DirReader for HookReader<F> {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        (self.hook)(path, n);
        platform::reader().list_dir(path, out)
    }
    fn dir_identity(&self, p: &Path) -> Option<FileIdentity> {
        platform::reader().dir_identity(p)
    }
    fn file_sizes(&self, p: &Path) -> Option<(u64, u64)> {
        platform::reader().file_sizes(p)
    }
    fn link_target(&self, p: &Path) -> Option<PathBuf> {
        platform::reader().link_target(p)
    }
}

#[test]
fn ac_3_3_files_changing_during_the_scan_are_ignored_and_a_rescan_sees_them() {
    let s = Scratch::new("change");
    for d in ["a", "b", "c", "d"] {
        for i in 0..5 {
            s.file(&format!("{d}/f{i}.bin"), 1_000);
        }
    }
    let root = s.0.clone();
    let before = 20_000u64;
    // While the root is listed (call 0) change things in folders that are listed later:
    // delete a whole folder, add a file to another, grow a third.
    let reader = Arc::new(HookReader {
        calls: AtomicUsize::new(0),
        hook: move |_p: &Path, n: usize| {
            if n == 0 {
                let _ = std::fs::remove_dir_all(root.join("a"));
                let _ = std::fs::write(root.join("b").join("new.bin"), vec![1u8; 500]);
                let _ = std::fs::write(root.join("c").join("f0.bin"), vec![1u8; 9_000]);
            }
        },
    });
    let svc = service_with(reader, Vec::new(), Limits::default(), DriveKind::Ssd);
    let ev = collect(
        &svc.start(request(
            vec![s.0.clone()],
            ScanKind::Full,
            ScanMode::Performance,
        ))
        .unwrap(),
    );
    assert!(
        failures(&ev).is_empty(),
        "a changing tree must not fail the scan"
    );
    let r = &results(&ev)[0];
    assert_eq!(r.summary.state, ResultState::Complete);
    assert!(r.summary.total_size > 0 && r.summary.total_size < before + 20_000);
    // The rescan sees the current state exactly: 15 old files minus a, b gained new.bin, c grew.
    let again = full(&s.0);
    assert_eq!(
        again.summary.total_size,
        (5 * 1_000 + 500) + (9_000 + 4 * 1_000) + 5 * 1_000
    );
}

#[test]
fn ac_3_4_and_3_5_progress_is_reported_and_cancel_keeps_a_partial_tree() {
    let s = Scratch::new("cancel");
    for d in 0..40 {
        s.file(&format!("d{d}/f.bin"), 100);
    }
    let stop = Arc::new(AtomicBool::new(false));
    // Slow listings so that the cancel arrives while the scan is running.
    let reader = Arc::new(HookReader {
        calls: AtomicUsize::new(0),
        hook: |_p: &Path, _n: usize| std::thread::sleep(Duration::from_millis(25)),
    });
    let _ = &stop;
    let svc = service_with(reader, Vec::new(), Limits::default(), DriveKind::Hdd);
    let h = svc
        .start(request(vec![s.0.clone()], ScanKind::Full, ScanMode::Normal))
        .unwrap();
    let mut events = Vec::new();
    let mut cancelled = false;
    while let Ok(e) = h.events.recv_timeout(Duration::from_secs(30)) {
        if matches!(e, ScanEvent::Progress(_)) && !cancelled {
            h.cancel_this();
            cancelled = true;
        }
        let last = matches!(e, ScanEvent::Finished { .. });
        events.push(e);
        if last {
            break;
        }
    }
    let progress: Vec<_> = events
        .iter()
        .filter_map(|e| {
            if let ScanEvent::Progress(p) = e {
                Some(p.clone())
            } else {
                None
            }
        })
        .collect();
    assert!(
        cancelled && !progress.is_empty(),
        "progress events arrive while scanning"
    );
    assert!(progress
        .iter()
        .any(|p| !p.current_folder.as_os_str().is_empty()));
    let r = &results(&events)[0];
    assert_eq!(
        r.summary.state,
        ResultState::Partial(PartialReason::Cancelled)
    );
    assert_eq!(PartialReason::Cancelled.label(), "partial: cancelled");
    assert!(
        r.source.node(0).is_some(),
        "the root and what was found are kept"
    );
    assert!(
        r.summary.file_count < 40,
        "it stopped early: {} files",
        r.summary.file_count
    );
}

#[test]
fn ac_5_1_and_5_4_the_system_root_is_skipped_and_cannot_be_a_start_point() {
    let s = fake_machine();
    let mut o = opts(ScanKind::Full, ScanMode::Performance);
    o.system_root = Some(s.path("FakeWindows"));
    let r = scan(&s.0, o.clone());
    let w = find_one(&r.source, "FakeWindows");
    assert_eq!(w.status, NodeStatus::SkippedProtected);
    assert_eq!((w.size, w.item_count), (0, 0), "size is not counted");
    assert!(find(&r.source, "big.dll").is_empty() && find(&r.source, "y.bin").is_empty());
    assert_eq!(
        NodeStatus::SkippedProtected.label(),
        Some("skipped: protected")
    );
    // Picking the system root, or anything inside it, starts no scan.
    for p in [
        s.path("FakeWindows"),
        s.path("FakeWindows/System32"),
        s.path("FakeWindows/WinSxS/x"),
    ] {
        let ev = collect(
            &service()
                .start(ScanRequest {
                    starts: vec![p.clone()],
                    options: o.clone(),
                })
                .unwrap(),
        );
        assert!(results(&ev).is_empty(), "{p:?} must not be scanned");
        assert!(
            matches!(failures(&ev)[0], CoreError::SystemFolderRefused(_)),
            "{p:?}"
        );
        assert!(!ev
            .iter()
            .any(|e| matches!(e, ScanEvent::ItemStarted { .. })));
    }
    // Spellings: trailing separator and `..` forms.
    let tricky = [
        PathBuf::from(format!(
            "{}{}",
            s.path("FakeWindows").display(),
            std::path::MAIN_SEPARATOR
        )),
        s.path("Users").join("..").join("FakeWindows"),
    ];
    for p in tricky {
        let ev = collect(
            &service()
                .start(ScanRequest {
                    starts: vec![p.clone()],
                    options: o.clone(),
                })
                .unwrap(),
        );
        assert!(
            matches!(failures(&ev)[0], CoreError::SystemFolderRefused(_)),
            "{p:?}"
        );
    }
    // A different case counts as the same folder only where the file system ignores case.
    if cfg!(windows) {
        let upper = PathBuf::from(s.path("FakeWindows").to_string_lossy().to_uppercase());
        let ev = collect(
            &service()
                .start(ScanRequest {
                    starts: vec![upper],
                    options: o,
                })
                .unwrap(),
        );
        assert!(!failures(&ev).is_empty());
    }
}

#[test]
fn ac_5_2_recycle_bin_and_system_volume_information_are_skipped() {
    let s = fake_machine();
    let protected = vec![s.path("$Recycle.Bin"), s.path("System Volume Information")];
    let svc = service_with(
        Arc::new(PlatformReader),
        protected,
        Limits::default(),
        DriveKind::Ssd,
    );
    let ev = collect(
        &svc.start(request(
            vec![s.0.clone()],
            ScanKind::Full,
            ScanMode::Performance,
        ))
        .unwrap(),
    );
    let r = &results(&ev)[0];
    for n in ["$Recycle.Bin", "System Volume Information"] {
        let i = find_one(&r.source, n);
        assert_eq!((i.status, i.size), (NodeStatus::SkippedProtected, 0), "{n}");
    }
    assert!(find(&r.source, "junk.bin").is_empty() && find(&r.source, "tracking.log").is_empty());
    // The platform really lists them as protected per drive.
    let list = platform::current().protected_folders();
    let text: Vec<String> = list
        .iter()
        .map(|p| p.to_string_lossy().to_lowercase())
        .collect();
    if cfg!(windows) {
        assert!(text.iter().any(|t| t.ends_with("$recycle.bin")), "{text:?}");
        assert!(
            text.iter()
                .any(|t| t.ends_with("system volume information")),
            "{text:?}"
        );
    }
}

#[test]
fn ac_5_3_users_and_program_folders_are_scanned() {
    let s = fake_machine();
    let mut o = opts(ScanKind::Full, ScanMode::Performance);
    o.system_root = Some(s.path("FakeWindows"));
    o.cloud_roots = vec![s.path("FakeOneDrive")];
    let r = scan(&s.0, o);
    for (n, size) in [
        ("Users", 100),
        ("Program Files", 2_000),
        ("Program Files (x86)", 3_000),
        ("ProgramData", 4_000),
    ] {
        let i = find_one(&r.source, n);
        assert_eq!((i.status, i.size), (NodeStatus::Normal, size), "{n}");
    }
}

#[test]
fn ac_5_5_cloud_folders_are_skipped_by_default_and_scanned_when_asked() {
    let s = fake_machine();
    let mut o = opts(ScanKind::Full, ScanMode::Performance);
    o.cloud_roots = vec![s.path("FakeOneDrive")];
    let r = scan(&s.0, o.clone());
    let c = find_one(&r.source, "FakeOneDrive");
    assert_eq!((c.status, c.size), (NodeStatus::SkippedCloud, 0));
    assert_eq!(NodeStatus::SkippedCloud.label(), Some("skipped: cloud"));
    assert!(find(&r.source, "doc.txt").is_empty());
    // "Include cloud folders" ticked.
    let mut inc = o.clone();
    inc.include_cloud = true;
    let r = scan(&s.0, inc);
    assert_eq!(find_one(&r.source, "FakeOneDrive").size, 7_000);
    // The cloud folder picked as the start point is scanned.
    let r = scan(&s.path("FakeOneDrive"), o);
    assert_eq!(r.summary.total_size, 7_000);
}

/// A reader that reports one file as a cloud placeholder.
struct PlaceholderReader;
impl DirReader for PlaceholderReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        platform::reader().list_dir(path, out)?;
        for e in out.iter_mut() {
            if e.name == "placeholder.dat" {
                e.cloud = true;
                e.allocated = 0;
            }
        }
        Ok(())
    }
    fn dir_identity(&self, p: &Path) -> Option<FileIdentity> {
        platform::reader().dir_identity(p)
    }
    fn file_sizes(&self, p: &Path) -> Option<(u64, u64)> {
        platform::reader().file_sizes(p)
    }
    fn link_target(&self, p: &Path) -> Option<PathBuf> {
        platform::reader().link_target(p)
    }
}

#[test]
fn ac_5_5_placeholder_files_count_zero_on_disk_and_are_flagged() {
    let s = Scratch::new("placeholder");
    s.file("placeholder.dat", 50_000);
    s.file("real.dat", 8_192);
    let svc = service_with(
        Arc::new(PlaceholderReader),
        Vec::new(),
        Limits::default(),
        DriveKind::Ssd,
    );
    let ev = collect(
        &svc.start(request(
            vec![s.0.clone()],
            ScanKind::Full,
            ScanMode::Performance,
        ))
        .unwrap(),
    );
    let r = &results(&ev)[0];
    let p = find_one(&r.source, "placeholder.dat");
    assert!(p.cloud_placeholder);
    assert_eq!(p.allocated, 0);
    assert!(!find_one(&r.source, "real.dat").cloud_placeholder);
}

#[test]
fn ac_5_6_links_and_loops_are_listed_not_followed() {
    let s = Scratch::new("loop");
    s.file("data/big.bin", 10_000);
    let target = s.path("data");
    if !make_dir_link(&s.0, &s.path("data/loop")) || !make_dir_link(&target, &s.path("alias")) {
        eprintln!("SKIPPED: this account cannot create directory links");
        return;
    }
    let r = full(&s.0);
    assert_eq!(
        r.summary.state,
        ResultState::Complete,
        "a loop must not hang or fail"
    );
    assert_eq!(r.summary.total_size, 10_000, "nothing is counted twice");
    for n in ["loop", "alias"] {
        let l = find_one(&r.source, n);
        assert_eq!((l.kind, l.size), (NodeKind::Link, 0), "{n}");
        assert!(l.link_target.is_some(), "target shown for {n}");
    }
    assert_eq!(find(&r.source, "big.bin").len(), 1);
}

#[test]
fn ac_6_4_unicode_very_long_names_and_paths_over_260_characters() {
    let s = Scratch::new("names");
    let unicode = [
        "caf\u{e9}.txt",
        "\u{65e5}\u{672c}\u{8a9e}.txt",
        "r\u{e9}sum\u{e9} \u{2603}.txt",
        "e\u{301}.txt",
        "emoji \u{1F600}.txt",
        "\u{0410}\u{0431}\u{0432}.txt",
    ];
    for (i, n) in unicode.iter().enumerate() {
        s.file(n, 10 + i);
    }
    let name255 = format!("{}.bin", "n".repeat(251));
    s.file(&name255, 77);
    let mut deep = String::new();
    for i in 0..9 {
        deep.push_str(&format!("{i}_{}/", "d".repeat(38)));
    }
    let rel = format!("{deep}end.txt");
    let file = s.file(&rel, 321);
    assert!(file.to_string_lossy().chars().count() > 300);
    let r = full(&s.0);
    assert_eq!(r.summary.state, ResultState::Complete);
    for (i, n) in unicode.iter().enumerate() {
        let i2 = find_one(&r.source, n);
        assert_eq!((i2.name.as_str(), i2.size), (*n, 10 + i as u64));
    }
    assert_eq!(find_one(&r.source, &name255).name.chars().count(), 255);
    let e = find_one(&r.source, "end.txt");
    assert_eq!(e.size, 321);
    let full_path = r.source.full_path(e.id).unwrap();
    assert!(
        full_path.chars().count() > 260,
        "path kept in full: {}",
        full_path.len()
    );
    assert!(full_path.ends_with("end.txt"));
    assert_eq!(
        r.source.breadcrumb(e.id).len(),
        11,
        "root + 9 folders + file"
    );
    assert_eq!(
        r.summary.total_size,
        (0..6).map(|i| 10 + i).sum::<u64>() + 77 + 321
    );
}

#[test]
fn edge_empty_folder_and_a_file_given_as_start_point() {
    let s = Scratch::new("empty");
    let r = full(&s.0);
    assert_eq!(
        (r.summary.file_count, r.summary.total_size, r.summary.state),
        (0, 0, ResultState::Complete)
    );
    let f = s.file("x.txt", 5);
    let ev = collect(
        &service()
            .start(request(vec![f], ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    assert!(results(&ev).is_empty() && !failures(&ev).is_empty());
}

#[test]
fn ac_1_3_missing_path_shows_a_message_and_starts_no_scan() {
    let s = Scratch::new("missing");
    let gone = s.path("does/not/exist");
    let ev = collect(
        &service()
            .start(request(
                vec![gone.clone()],
                ScanKind::Full,
                ScanMode::Normal,
            ))
            .unwrap(),
    );
    assert!(matches!(&failures(&ev)[0], CoreError::PathNotFound(p) if *p == gone));
    assert!(!ev
        .iter()
        .any(|e| matches!(e, ScanEvent::ItemStarted { .. })));
    assert!(failures(&ev)[0].to_string().contains("does not exist"));
    assert!(matches!(
        ev.last(),
        Some(ScanEvent::Finished {
            cancelled_all: false
        })
    ));
}

#[test]
fn ac_1_4_queued_start_points_run_in_order_one_after_another() {
    let s = Scratch::new("queue");
    s.file("a/1.bin", 10);
    s.file("b/2.bin", 20);
    s.file("c/3.bin", 30);
    let starts = vec![s.path("a"), s.path("b"), s.path("c")];
    let ev = collect(
        &service()
            .start(request(starts.clone(), ScanKind::Full, ScanMode::Normal))
            .unwrap(),
    );
    let order: Vec<String> = ev
        .iter()
        .filter_map(|e| match e {
            ScanEvent::ItemStarted { index, .. } => Some(format!("s{index}")),
            ScanEvent::ItemFinished { index, .. } => Some(format!("f{index}")),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["s0", "f0", "s1", "f1", "s2", "f2"]);
    let sizes: Vec<u64> = results(&ev).iter().map(|r| r.summary.total_size).collect();
    assert_eq!(sizes, [10, 20, 30]);
}

#[test]
fn ac_2_3_to_2_5_quick_scan_is_approximate_and_a_full_scan_clears_it() {
    let s = Scratch::new("quick");
    s.file("a/1.bin", 1_000);
    s.file("b/2.bin", 2_000);
    let q = scan(&s.0, opts(ScanKind::Quick, ScanMode::Normal));
    assert!(q.summary.approximate && q.summary.scan_kind == ScanKind::Quick);
    assert_eq!(q.summary.total_size, 3_000, "metadata only, same sizes");
    let f = full(&s.0);
    assert!(!f.summary.approximate && f.summary.scan_kind == ScanKind::Full);
    // Quick scan lists a folder it cannot read as "no access" (AC-2.3) - see the no-access test.
}

#[test]
fn edge_a_folder_without_access_is_listed_and_the_rest_is_scanned() {
    let s = Scratch::new("access");
    s.file("ok/a.bin", 1_000);
    s.file("noaccess/secret.dat", 1_024);
    let na = s.path("noaccess");
    if !deny_listing(&na) {
        eprintln!(
            "SKIPPED: could not remove access to a folder (running as administrator or root?)"
        );
        return;
    }
    // If the account can still list it (administrator), the test cannot say anything.
    if std::fs::read_dir(&na).is_ok() {
        eprintln!("SKIPPED: folder still readable");
        restore(&na);
        return;
    }
    for kind in [ScanKind::Full, ScanKind::Quick] {
        let r = scan(&s.0, opts(kind, ScanMode::Performance));
        let n = find_one(&r.source, "noaccess");
        assert_eq!(n.status, NodeStatus::NoAccess, "{kind:?}");
        assert_eq!(NodeStatus::NoAccess.label(), Some("no access"));
        assert_eq!(r.summary.no_access_count, 1);
        assert_eq!(find_one(&r.source, "a.bin").size, 1_000);
        assert_eq!(r.summary.state, ResultState::Complete);
    }
    restore(&na);
}

#[cfg(windows)]
fn deny_listing(p: &Path) -> bool {
    let user = std::env::var("USERNAME").unwrap_or_default();
    std::process::Command::new("icacls")
        .arg(p)
        .arg("/deny")
        .arg(format!("{user}:(OI)(CI)(RD)"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}
#[cfg(windows)]
fn restore(p: &Path) {
    let _ = std::process::Command::new("icacls")
        .arg(p)
        .arg("/reset")
        .output();
}
#[cfg(unix)]
fn deny_listing(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o000)).is_ok()
}
#[cfg(unix)]
fn restore(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
}

#[test]
fn edge_the_portable_reader_agrees_with_the_platform_reader_on_a_real_tree() {
    let s = Scratch::new("portable");
    for i in 0..30 {
        s.file(&format!("d{}/e{}/f{i}.bin", i % 4, i % 3), 17 * i + 1);
    }
    let std_svc = service_with(
        Arc::new(platform::StdReader),
        Vec::new(),
        Limits::default(),
        DriveKind::Ssd,
    );
    let a = results(&collect(
        &std_svc
            .start(request(
                vec![s.0.clone()],
                ScanKind::Full,
                ScanMode::Performance,
            ))
            .unwrap(),
    ))[0]
        .summary
        .clone();
    let b = full(&s.0).summary;
    assert_eq!(
        (a.total_size, a.file_count, a.folder_count),
        (b.total_size, b.file_count, b.folder_count)
    );
}
