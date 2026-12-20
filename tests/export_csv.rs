//! Acceptance tests T2: CSV export. Criteria AC-9.1 to AC-9.6, AC-9.1a.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::export::{CsvExport, COLUMNS};
use folder_lookup::core::source::TreeSource;
use folder_lookup::core::tree::{FinishInfo, NewEntry, ScanTree};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const NASTY: [&str; 12] = [
    "=SUM(1+1).txt",
    "+cmd.txt",
    "-dash.txt",
    "@at.txt",
    "plain.txt",
    "comma, inside.txt",
    "quote \"inside\".txt",
    "line\nbreak.txt",
    "caf\u{e9} cr\u{e8}me.txt",
    "\u{65e5}\u{672c}\u{8a9e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}.txt",
    "emoji \u{1F600}.txt",
    "=HYPERLINK(\"http://x\",\"y\").txt",
];

/// root / sub (folder with NASTY files) , root / other (folder with 2 files), root / top.bin
fn tree(root: &Path, kind: ScanKind, whole_drive: bool) -> Arc<dyn ResultsSource> {
    let mut t = ScanTree::new(
        root.to_path_buf(),
        kind,
        ScanMode::Performance,
        whole_drive,
        Some(1_700_000_000),
        64,
    );
    let top = [
        OsString::from("sub"),
        OsString::from("other"),
        OsString::from("top.bin"),
    ];
    let r = t
        .add_children(
            0,
            &[
                NewEntry::folder(&top[0], Some(1_700_000_100)),
                NewEntry::folder(&top[1], Some(1_700_000_200)),
                NewEntry::file(&top[2], 5_000, 8_192, Some(1_700_000_300)),
            ],
        )
        .unwrap();
    let names: Vec<OsString> = NASTY.iter().map(OsString::from).collect();
    let kids: Vec<NewEntry<'_>> = names
        .iter()
        .enumerate()
        .map(|(i, n)| NewEntry::file(n, 100 + i as u64, 4_096, Some(1_700_001_000 + i as i64)))
        .collect();
    t.add_children(r.start, &kids).unwrap();
    let o = [OsString::from("o1.dat"), OsString::from("o2.dat")];
    t.add_children(
        r.start + 1,
        &[
            NewEntry::file(&o[0], 10, 4096, None),
            NewEntry::file(&o[1], 20, 4096, None),
        ],
    )
    .unwrap();
    t.finish(FinishInfo::complete(Duration::from_secs(1)));
    Arc::new(TreeSource::new(t))
}

/// RFC 4180 reader: CRLF records, quoted fields with doubled quotes and line breaks inside.
fn parse(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field) = (Vec::new(), Vec::new(), String::new());
    let mut q = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if q {
            match c {
                '"' if it.peek() == Some(&'"') => {
                    field.push('"');
                    it.next();
                }
                '"' => q = false,
                _ => field.push(c),
            }
        } else {
            match c {
                '"' => q = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' if it.peek() == Some(&'\n') => {
                    it.next();
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    assert!(!q, "unterminated quote");
    rows
}

fn export(
    src: &Arc<dyn ResultsSource>,
    dest: &Path,
    scope: ExportScope,
    q: QueryRequest,
) -> Result<ExportReport, CoreError> {
    CsvExport::new(Arc::clone(src))
        .with_app_data_dir(None)
        .with_utc_offset(|_| 0)
        .export(&ExportRequest {
            scope,
            destination: dest.to_path_buf(),
            query: q,
        })
}

fn read(dest: &Path) -> (Vec<u8>, Vec<Vec<String>>) {
    let bytes = std::fs::read(dest).unwrap();
    let text = String::from_utf8(bytes[3..].to_vec()).expect("valid UTF-8");
    (bytes, parse(&text))
}

#[test]
fn ac_9_2_and_9_3_exact_columns_bom_rfc4180_and_unicode_round_trip() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    let src = tree(&scanned.0, ScanKind::Full, false);
    let dest = out.path("all.csv");
    let rep = export(&src, &dest, ExportScope::WholeScan, QueryRequest::new(0)).unwrap();
    let (bytes, rows) = read(&dest);
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF", "UTF-8 byte order mark");
    assert!(
        bytes.windows(2).filter(|w| w == b"\r\n").count() >= rows.len(),
        "CRLF line ends"
    );
    assert_eq!(
        rows[0],
        [
            "Name",
            "Type",
            "Full path",
            "Parent folder",
            "Size (bytes)",
            "Allocated size (bytes)",
            "Item count",
            "Modified",
            "Approximate"
        ]
    );
    assert_eq!(rows[0], COLUMNS.map(String::from));
    let total = 1 + 3 + NASTY.len() + 2;
    assert_eq!(rep.rows as usize, total);
    assert_eq!(rows.len(), total + 1, "header + one row per entry");
    assert!(
        rows.iter().all(|r| r.len() == 9),
        "every record has 9 fields"
    );
    // Names with comma, quote, line break, accents, CJK and emoji come back unchanged.
    for n in [
        "comma, inside.txt",
        "quote \"inside\".txt",
        "line\nbreak.txt",
        "caf\u{e9} cr\u{e8}me.txt",
        "\u{65e5}\u{672c}\u{8a9e}\u{30d5}\u{30a1}\u{30a4}\u{30eb}.txt",
        "emoji \u{1F600}.txt",
        "plain.txt",
    ] {
        let row = rows
            .iter()
            .find(|r| r[0] == n)
            .unwrap_or_else(|| panic!("{n:?} missing"));
        assert_eq!(row[1], "File");
        assert!(row[2].ends_with(n), "full path: {}", row[2]);
        assert!(row[2].starts_with(scanned.0.to_str().unwrap()));
    }
    let sub = rows.iter().find(|r| r[0] == "sub").unwrap();
    assert_eq!((sub[1].as_str(), sub[6].as_str()), ("Folder", "12"));
    let top = rows.iter().find(|r| r[0] == "top.bin").unwrap();
    assert_eq!(
        (top[4].as_str(), top[5].as_str(), top[8].as_str()),
        ("5000", "8192", "no")
    );
    assert_eq!(top[3], scanned.0.to_str().unwrap(), "parent folder");
    assert_eq!(
        top[7], "2023-11-14 22:18:20",
        "modified, local time (offset 0 here)"
    );
}

#[test]
fn ac_9_4_formula_guard_on_the_four_characters() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    let src = tree(&scanned.0, ScanKind::Full, false);
    let dest = out.path("guard.csv");
    export(&src, &dest, ExportScope::WholeScan, QueryRequest::new(0)).unwrap();
    let (_, rows) = read(&dest);
    for (raw, shown) in [
        ("=SUM(1+1).txt", "'=SUM(1+1).txt"),
        ("+cmd.txt", "'+cmd.txt"),
        ("-dash.txt", "'-dash.txt"),
        ("@at.txt", "'@at.txt"),
        (
            "=HYPERLINK(\"http://x\",\"y\").txt",
            "'=HYPERLINK(\"http://x\",\"y\").txt",
        ),
    ] {
        assert!(
            rows.iter().any(|r| r[0] == shown),
            "{raw:?} must be written as {shown:?}"
        );
        assert!(
            !rows.iter().any(|r| r[0] == raw),
            "{raw:?} must not appear unguarded"
        );
    }
    assert!(
        rows.iter().any(|r| r[0] == "plain.txt"),
        "normal names get no apostrophe"
    );
}

#[test]
fn ac_9_1_what_i_see_versus_whole_scan_and_9_1a() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    let src = tree(&scanned.0, ScanKind::Full, false);
    // Nothing filtered, all folders closed: only the visible rows (one per top-level entry).
    let dest = out.path("see.csv");
    let r = export(&src, &dest, ExportScope::WhatISee, QueryRequest::new(0)).unwrap();
    let (_, rows) = read(&dest);
    let names: Vec<_> = rows[1..].iter().map(|r| r[0].clone()).collect();
    assert_eq!(r.rows as usize, rows.len() - 1);
    assert!(names.contains(&"sub".to_string()) && names.contains(&"top.bin".to_string()));
    assert!(
        !names.contains(&"plain.txt".to_string()) && !names.contains(&"o1.dat".to_string()),
        "a closed folder is one row: {names:?}"
    );
    // One folder opened: its children appear.
    let sub_id = find_one(&src, "sub").id;
    let mut q = QueryRequest::new(0);
    q.expanded.insert(sub_id);
    let r2 = export(&src, &out.path("open.csv"), ExportScope::WhatISee, q).unwrap();
    assert_eq!(r2.rows, r.rows + NASTY.len() as u64);
    // A search makes a flat list: only matches, sorted as chosen (size descending).
    let mut q = QueryRequest::new(0);
    q.search = ".DAT".into();
    q.sort = SortKey::Size;
    q.direction = SortDirection::Descending;
    export(&src, &out.path("search.csv"), ExportScope::WhatISee, q).unwrap();
    let (_, rows) = read(&out.path("search.csv"));
    let names: Vec<_> = rows[1..].iter().map(|r| r[0].as_str()).collect();
    assert_eq!(names, ["o2.dat", "o1.dat"]);
    // A size filter.
    let mut q = QueryRequest::new(0);
    q.size = SizeFilter::parse("1", SizeUnit::KB, "", SizeUnit::B).unwrap();
    export(&src, &out.path("size.csv"), ExportScope::WhatISee, q).unwrap();
    let (_, rows) = read(&out.path("size.csv"));
    assert!(rows[1..]
        .iter()
        .all(|r| r[4].parse::<u64>().unwrap() >= 1024));
    // Whole scan ignores the query completely.
    let mut q = QueryRequest::new(0);
    q.search = "zzz-no-match".into();
    let all = export(&src, &out.path("whole.csv"), ExportScope::WholeScan, q).unwrap();
    assert_eq!(all.rows as usize, 1 + 3 + NASTY.len() + 2);
}

#[test]
fn ac_9_2_the_approximate_column_follows_the_scan_kind() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    for (kind, want) in [(ScanKind::Quick, "yes"), (ScanKind::Full, "no")] {
        let src = tree(&scanned.0, kind, false);
        let d = out.path(&format!("{kind:?}.csv"));
        export(&src, &d, ExportScope::WholeScan, QueryRequest::new(0)).unwrap();
        let (_, rows) = read(&d);
        assert!(rows[1..].iter().all(|r| r[8] == want), "{kind:?}");
    }
}

#[test]
fn ac_9_5_destination_rules() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    let app = Scratch::new("appdata");
    std::fs::create_dir_all(scanned.path("sub")).unwrap();
    let src = tree(&scanned.0, ScanKind::Full, false);
    let svc = || CsvExport::new(Arc::clone(&src)).with_app_data_dir(Some(app.0.clone()));
    // Inside the scanned folder, at any depth: refused, and nothing is written.
    for inside in [scanned.path("a.csv"), scanned.path("sub/b.csv")] {
        assert!(
            matches!(
                svc().check_destination(&inside),
                Err(CoreError::InsideScannedFolder(_))
            ),
            "{inside:?}"
        );
        let req = ExportRequest {
            scope: ExportScope::WholeScan,
            destination: inside.clone(),
            query: QueryRequest::new(0),
        };
        assert!(svc().export(&req).is_err());
        assert!(!inside.exists());
    }
    // Elsewhere: allowed.
    assert_eq!(
        svc().check_destination(&out.path("ok.csv")),
        Ok(DestinationCheck::Allowed)
    );
    // A folder link that leads into the scanned folder is refused too.
    let link = out.path("sneaky");
    if make_dir_link(&scanned.0, &link) {
        let d = link.join("c.csv");
        assert!(
            matches!(
                svc().check_destination(&d),
                Err(CoreError::InsideScannedFolder(_))
            ),
            "link into scan"
        );
        assert!(!scanned.path("c.csv").exists());
    }
    // A missing folder, a folder as the file name and a relative path are refused.
    assert!(svc().check_destination(&out.path("nope/x.csv")).is_err());
    assert!(svc().check_destination(&out.0).is_err());
    assert!(svc().check_destination(Path::new("relative.csv")).is_err());
    // The exception: after a whole-drive scan a location on that drive is allowed after a notice.
    let whole = tree(&scanned.0, ScanKind::Full, true);
    let svc = CsvExport::new(Arc::clone(&whole)).with_app_data_dir(Some(app.0.clone()));
    let inside = scanned.path("drive.csv");
    match svc.check_destination(&inside).unwrap() {
        DestinationCheck::AllowedAfterNotice(n) => assert!(!n.is_empty()),
        other => panic!("expected a notice, got {other:?}"),
    }
    svc.export(&ExportRequest {
        scope: ExportScope::WholeScan,
        destination: inside.clone(),
        query: QueryRequest::new(0),
    })
    .unwrap();
    assert!(inside.exists());
    // The app's own folder is always allowed, even when it lies inside the scanned folder.
    let inner_app = scanned.path("FolderLookup");
    std::fs::create_dir_all(&inner_app).unwrap();
    let svc = CsvExport::new(Arc::clone(&src)).with_app_data_dir(Some(inner_app.clone()));
    assert_eq!(
        svc.check_destination(&inner_app.join("x.csv")),
        Ok(DestinationCheck::Allowed)
    );
}

#[test]
fn ac_9_6_the_export_writes_exactly_one_file_and_changes_nothing_else() {
    let scanned = Scratch::new("scanned");
    let out = Scratch::new("out");
    scanned.file("data/a.bin", 1_000);
    let before = hash_tree(&scanned.0);
    let src = full(&scanned.0).source;
    let dest = out.path("result.csv");
    export(&src, &dest, ExportScope::WholeScan, QueryRequest::new(0)).unwrap();
    let listing: Vec<PathBuf> = std::fs::read_dir(&out.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(listing, [dest], "no temporary or side files");
    assert_eq!(
        hash_tree(&scanned.0),
        before,
        "the scanned tree is untouched"
    );
}
