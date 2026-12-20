//! Regression tests for the defects the Reviewer reproduced (`Progress\reviewer-2026-12-19.md`):
//! B1, B2, I1, I2, I6. They describe the CORRECT behaviour, so they fail while a defect is open.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::export::CsvExport;
use folder_lookup::core::modes::Limits;
use folder_lookup::platform::{self, DirReader, FileIdentity, RawEntry};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// B1: a junction (or symlink) that leads to a disk holding the fake system root and the fake
/// cloud root. Scanning through the alias must skip them exactly like a direct scan.
#[test]
fn b1_scanning_through_a_junction_still_skips_the_system_root_and_cloud_folders() {
    let disk = Scratch::new("disk");
    disk.file("Windows/System32/big.dll", 1_000);
    disk.file("OneDrive/doc.txt", 1_000);
    disk.file("Data/mine.txt", 1_000);
    let alias = Scratch::new("alias");
    let jump = alias.path("jump");
    if !make_dir_link(&disk.0, &jump) {
        eprintln!("SKIPPED: cannot create a directory link");
        return;
    }
    let mut o = ScanOptions::new(ScanKind::Full, ScanMode::Performance);
    o.system_root = Some(disk.path("Windows"));
    o.cloud_roots = vec![disk.path("OneDrive")];
    let direct = scan(&disk.0, o.clone());
    assert_eq!(direct.summary.total_size, 1_000, "direct start: only Data");
    let ev = collect(
        &service()
            .start(ScanRequest {
                starts: vec![jump.clone()],
                options: o,
            })
            .unwrap(),
    );
    let via = &results(&ev)[0];
    assert_eq!(
        via.summary.total_size, 1_000,
        "through the junction the Windows and OneDrive folders must be skipped too"
    );
    assert_eq!(
        find_one(&via.source, "Windows").status,
        NodeStatus::SkippedProtected
    );
    assert_eq!(
        find_one(&via.source, "OneDrive").status,
        NodeStatus::SkippedCloud
    );
}

/// B2: a chosen destination that is a link to a scanned file must never destroy that file.
#[test]
fn b2_export_never_overwrites_a_scanned_file_through_a_hard_link_or_symlink() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    let victim = scanned.file("f.txt", 1_000);
    let original = std::fs::read(&victim).unwrap();
    let src = full(&scanned.0).source;
    let exp = || CsvExport::new(Arc::clone(&src)).with_app_data_dir(None);
    let req = |d: &Path| ExportRequest {
        scope: ExportScope::WholeScan,
        destination: d.to_path_buf(),
        query: QueryRequest::new(0),
    };
    // Hard link: out\report.csv and scanned\f.txt are one file.
    let hard = out.path("report.csv");
    std::fs::hard_link(&victim, &hard).unwrap();
    let _ = exp().export(&req(&hard));
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        original,
        "the scanned file was changed through a hard link"
    );
    // Symbolic link (needs a privilege on Windows; skipped when not allowed).
    let sym = out.path("sym.csv");
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&victim, &sym).is_ok();
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&victim, &sym).is_ok();
    if made {
        let _ = exp().export(&req(&sym));
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            original,
            "the scanned file was changed through a symlink"
        );
    } else {
        eprintln!("symlink part SKIPPED: no privilege to create symlinks");
    }
}

/// I6: a failed export must leave an existing file as it was.
#[test]
fn i6_a_failed_export_keeps_the_previous_file() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    scanned.file("a.txt", 10);
    let src = full(&scanned.0).source;
    let dest = out.path("old.csv");
    std::fs::write(&dest, b"previous report").unwrap();
    let mut q = QueryRequest::new(999_999); // an unknown root: the query fails
    q.search = "a".into();
    let r = CsvExport::new(src)
        .with_app_data_dir(None)
        .export(&ExportRequest {
            scope: ExportScope::WhatISee,
            destination: dest.clone(),
            query: q,
        });
    assert!(r.is_err());
    assert_eq!(
        std::fs::read(&dest).unwrap(),
        b"previous report",
        "the old report was destroyed by a failed export"
    );
}

/// I2: with hard links, the name that carries the size must not depend on thread timing.
#[test]
fn i2_the_hard_link_owner_is_the_same_on_every_scan() {
    let s = Scratch::new("owner");
    let orig = s.file("d10/data.bin", 7_000);
    for d in ["d11", "d12", "d13"] {
        std::fs::create_dir_all(s.path(d)).unwrap();
        std::fs::hard_link(&orig, s.path(&format!("{d}/data.bin"))).unwrap();
    }
    for i in 0..8 {
        s.file(&format!("pad{i}/x.bin"), 10);
    }
    let mut owners = std::collections::BTreeSet::new();
    for _ in 0..40 {
        let r = full(&s.0);
        assert_eq!(r.summary.total_size, 7_000 + 80);
        let o: Vec<String> = find(&r.source, "data.bin")
            .into_iter()
            .filter(|n| n.size > 0)
            .map(|n| r.source.full_path(n.id).unwrap())
            .collect();
        assert_eq!(o.len(), 1);
        owners.insert(o[0].clone());
    }
    assert_eq!(owners.len(), 1, "the size moved between names: {owners:?}");
}

/// I1: a file system that reports the same (zero) id for everything must not look like a loop
/// or like hard links.
struct ZeroIds;
impl DirReader for ZeroIds {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        platform::reader().list_dir(path, out)?;
        for e in out.iter_mut() {
            e.identity = Some(FileIdentity {
                volume: 0,
                index: 0,
            });
        }
        Ok(())
    }
    fn dir_identity(&self, _p: &Path) -> Option<FileIdentity> {
        Some(FileIdentity {
            volume: 0,
            index: 0,
        })
    }
    fn file_sizes(&self, p: &Path) -> Option<(u64, u64)> {
        platform::reader().file_sizes(p)
    }
    fn link_target(&self, p: &Path) -> Option<PathBuf> {
        platform::reader().link_target(p)
    }
}

#[test]
fn i1_ids_that_are_all_zero_do_not_make_every_file_a_hard_link_or_every_folder_a_loop() {
    let s = Scratch::new("zero");
    s.file("a/one.bin", 1_000);
    s.file("b/two.bin", 2_000);
    s.file("b/c/three.bin", 3_000);
    let svc = service_with(
        Arc::new(ZeroIds),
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
    assert_eq!(
        r.summary.total_size, 6_000,
        "a file system without ids gave wrong totals"
    );
    assert!(find(&r.source, "c")
        .iter()
        .all(|n| n.status == NodeStatus::Normal));
}
