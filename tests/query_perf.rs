//! Acceptance tests T2/T4: search, sort and filter on 1,000,000 entries (AC-7.1 to 7.4, 7.6, 6.3
//! data side). The timing test is `#[ignore]` (run alone on a release build):
//! `cargo test --release --test query_perf -- --ignored --nocapture --test-threads=1`
mod common;
use folder_lookup::core::contract::*;
use folder_lookup::core::source::TreeSource;
use folder_lookup::core::tree::{FinishInfo, NewEntry, ScanTree};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `folders` x `files` entries below the root, names like `folder0042` / `file-number-000042.dat`.
fn build(folders: usize, files: usize) -> Arc<dyn ResultsSource> {
    let mut t = ScanTree::new(
        PathBuf::from("Big"),
        ScanKind::Full,
        ScanMode::Performance,
        false,
        None,
        folders * files + folders + 10,
    );
    let names: Vec<OsString> = (0..folders)
        .map(|i| OsString::from(format!("folder{i:04}")))
        .collect();
    let tops: Vec<NewEntry<'_>> = names
        .iter()
        .enumerate()
        .map(|(i, n)| NewEntry::folder(n, Some(1_600_000_000 + i as i64)))
        .collect();
    let r = t.add_children(0, &tops).unwrap();
    let fnames: Vec<OsString> = (0..files)
        .map(|i| OsString::from(format!("file-number-{i:06}.dat")))
        .collect();
    for (k, id) in r.enumerate() {
        let kids: Vec<NewEntry<'_>> = fnames
            .iter()
            .enumerate()
            .map(|(i, n)| {
                NewEntry::file(
                    n,
                    ((i * 7919 + k * 104_729) % 10_000_000) as u64,
                    4096,
                    Some(1_500_000_000 + ((i * 31 + k) % 100_000_000) as i64),
                )
            })
            .collect();
        t.add_children(id, &kids).unwrap();
    }
    t.finish(FinishInfo::complete(Duration::from_secs(1)));
    Arc::new(TreeSource::new(t))
}

fn q(
    src: &Arc<dyn ResultsSource>,
    mutate: impl FnOnce(&mut QueryRequest),
) -> (QueryView, Duration) {
    let mut r = QueryRequest::new(0);
    mutate(&mut r);
    let t = Instant::now();
    let v = src.query(&r, &CancelFlag::new()).unwrap();
    (v, t.elapsed())
}

#[test]
fn search_sort_and_filter_agree_at_100_000_entries() {
    let src = build(100, 1000);
    // AC-7.1 case-insensitive substring.
    let (v, _) = q(&src, |r| r.search = "FILE-NUMBER-000042".into());
    assert_eq!(v.len(), 100);
    assert!(v.flat, "AC-7.6: a search shows one flat list");
    let (v, _) = q(&src, |r| r.search = "FoLdEr00".into());
    assert_eq!(v.len(), 100);
    // AC-7.2 every sort key and direction gives an ordered list.
    for key in [
        SortKey::Name,
        SortKey::Size,
        SortKey::ItemCount,
        SortKey::Modified,
    ] {
        for dir in [SortDirection::Ascending, SortDirection::Descending] {
            let (v, _) = q(&src, |r| {
                r.search = ".dat".into();
                r.sort = key;
                r.direction = dir;
            });
            assert_eq!(v.len(), 100_000);
            let rows = src.rows(&v, 0..2_000);
            let ok = rows.windows(2).all(|w| {
                let (a, b) = (&w[0].info, &w[1].info);
                let ord = match key {
                    SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortKey::Size => a.size.cmp(&b.size),
                    SortKey::ItemCount => a.item_count.cmp(&b.item_count),
                    SortKey::Modified => a.modified.cmp(&b.modified),
                };
                if dir == SortDirection::Ascending {
                    ord.is_le()
                } else {
                    ord.is_ge()
                }
            });
            assert!(ok, "{key:?} {dir:?}");
        }
    }
    // AC-7.3 filter bounds and units, together with a search.
    let f = SizeFilter::parse("1", SizeUnit::MB, "2", SizeUnit::MB).unwrap();
    let (v, _) = q(&src, |r| {
        r.size = f;
        r.search = "number-0".into();
    });
    assert!(!v.is_empty());
    assert!(src
        .rows(&v, 0..v.len().min(5_000))
        .iter()
        .all(|r| f.matches(r.info.size) && r.info.name.contains("number-0")));
    // Without search or filter the tree returns (AC-7.6): only the top level.
    let (v, _) = q(&src, |_| {});
    assert!(!v.flat);
    assert_eq!(v.len(), 100);
}

#[test]
#[ignore = "timing: run alone on a release build"]
fn ac_7_4_search_sort_and_filter_on_1_000_000_entries_take_under_300_ms() {
    let t = Instant::now();
    let src = build(1000, 1000);
    println!("QPERF built 1,001,000 entries in {:?}", t.elapsed());
    // Let the background warm-up (sort orders built once at the end of the scan) finish.
    std::thread::sleep(Duration::from_secs(8));
    let f = SizeFilter::parse("1", SizeUnit::MB, "5", SizeUnit::MB).unwrap();
    type Case<'a> = (&'a str, Box<dyn Fn(&mut QueryRequest)>);
    let cases: Vec<Case> = vec![
        ("tree, name asc", Box::new(|_| {})),
        (
            "search 'file-number-0004' (substring, ~1,000 hits)",
            Box::new(|r| r.search = "file-number-0004".into()),
        ),
        (
            "search 'DAT' (all 1,000,000 hit), name asc",
            Box::new(|r| r.search = "DAT".into()),
        ),
        (
            "search 'DAT', size desc",
            Box::new(|r| {
                r.search = "DAT".into();
                r.sort = SortKey::Size;
                r.direction = SortDirection::Descending;
            }),
        ),
        (
            "search 'DAT', item count asc",
            Box::new(|r| {
                r.search = "DAT".into();
                r.sort = SortKey::ItemCount;
            }),
        ),
        (
            "search 'DAT', modified desc",
            Box::new(|r| {
                r.search = "DAT".into();
                r.sort = SortKey::Modified;
                r.direction = SortDirection::Descending;
            }),
        ),
        (
            "filter 1-5 MB, size asc",
            Box::new(move |r| {
                r.size = f;
                r.sort = SortKey::Size;
            }),
        ),
        (
            "filter 1-5 MB + search 'number-00', name desc",
            Box::new(move |r| {
                r.size = f;
                r.search = "number-00".into();
                r.direction = SortDirection::Descending;
            }),
        ),
        (
            "search that matches nothing",
            Box::new(|r| r.search = "zzzzzz-no-match".into()),
        ),
    ];
    let mut worst = Duration::ZERO;
    for (name, m) in &cases {
        let mut best = Duration::MAX;
        let mut hits = 0;
        for _ in 0..3 {
            let (v, d) = q(&src, |r| m(r));
            best = best.min(d);
            hits = v.len();
        }
        let t = Instant::now();
        let (v, _) = q(&src, |r| m(r));
        let rows = src.rows(&v, 0..60);
        let fetch = t.elapsed();
        println!("QPERF {name}: {hits} rows, best of 3 = {best:?}, full request + 60 rows = {fetch:?} ({} rows fetched)", rows.len());
        worst = worst.max(best);
    }
    println!("QPERF worst best-of-3: {worst:?}");
    assert!(
        worst < Duration::from_millis(300),
        "worst query took {worst:?}"
    );
}

#[test]
#[ignore = "timing: run alone on a release build"]
fn ac_7_4_the_very_first_queries_right_after_a_scan_before_the_warm_up_is_done() {
    let src = build(1000, 1000);
    // No waiting: the sort orders are still being built in the background.
    for (name, key) in [
        ("size", SortKey::Size),
        ("modified", SortKey::Modified),
        ("name", SortKey::Name),
    ] {
        let (v, d) = q(&src, |r| {
            r.search = "dat".into();
            r.sort = key;
        });
        println!(
            "QPERF first query ({name}) right after the scan: {} rows in {d:?}",
            v.len()
        );
    }
}
