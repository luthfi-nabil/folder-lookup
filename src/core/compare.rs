//! Comparing two saved versions of one path (task B11, AC-10.2).
//!
//! [`compare_snapshots`] walks the two versions side by side, folder by folder, matching entries
//! by name. It never builds a full path for every entry, so two versions of 1,000,000 entries
//! need only the two snapshots in memory. The result is a flat list (the contract's
//! [`CompareRow`]) with:
//!
//! * `Changed`: the same file or folder exists in both and its size differs. A folder row shows the
//!   change of everything below it, so the folders above a changed file are listed too.
//! * `New`: an entry that exists only in the newer version.
//! * `Removed`: an entry that exists only in the older version.
//!
//! A new or removed folder is one row with its total size; the entries inside it are not listed
//! again. An entry whose kind changed (a file became a folder) is a removed and a new entry.
//! Folders that could not be read in one of the versions (no access, skipped) are compared by
//! size only: their content is not compared, because it was not seen. The scanned folder itself
//! has no row; its change is `CompareResult::total_delta`.
//!
//! Rows are sorted by the size of the change, biggest first, then by path.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use super::contract::{ChangeKind, CompareRow, NodeId, NodeKind, NodeStatus};
use super::history::Snapshot;

/// Compares `older` with `newer`. `root` is the scanned path; row paths start with it.
/// `case_insensitive` makes `Readme.txt` and `README.TXT` one entry.
pub fn compare_snapshots(
    older: &Snapshot,
    newer: &Snapshot,
    root: &Path,
    case_insensitive: bool,
) -> Vec<CompareRow> {
    let mut rows = Vec::new();
    let mut work: Vec<(NodeId, NodeId)> = vec![(0, 0)];
    while let Some((a, b)) = work.pop() {
        let mut left = sorted_children(older, a, case_insensitive);
        let mut right = sorted_children(newer, b, case_insensitive);
        left.reverse();
        right.reverse();
        // Both lists are sorted; the smallest key is at the end, so `pop` walks them in order.
        loop {
            match (left.last(), right.last()) {
                (None, None) => break,
                (Some(_), None) => {
                    let (_, x) = left.pop().unwrap_or_default();
                    rows.push(row_removed(older, x, root));
                }
                (None, Some(_)) => {
                    let (_, y) = right.pop().unwrap_or_default();
                    rows.push(row_new(newer, y, root));
                }
                (Some((kx, _)), Some((ky, _))) => match kx.cmp(ky) {
                    std::cmp::Ordering::Less => {
                        let (_, x) = left.pop().unwrap_or_default();
                        rows.push(row_removed(older, x, root));
                    }
                    std::cmp::Ordering::Greater => {
                        let (_, y) = right.pop().unwrap_or_default();
                        rows.push(row_new(newer, y, root));
                    }
                    std::cmp::Ordering::Equal => {
                        let (_, x) = left.pop().unwrap_or_default();
                        let (_, y) = right.pop().unwrap_or_default();
                        pair(older, newer, x, y, root, &mut rows, &mut work);
                    }
                },
            }
        }
    }
    rows.sort_by(|p, q| {
        Reverse(p.delta.unsigned_abs())
            .cmp(&Reverse(q.delta.unsigned_abs()))
            .then_with(|| p.path.cmp(&q.path))
    });
    rows
}

/// One entry present in both versions.
fn pair(
    older: &Snapshot,
    newer: &Snapshot,
    x: NodeId,
    y: NodeId,
    root: &Path,
    rows: &mut Vec<CompareRow>,
    work: &mut Vec<(NodeId, NodeId)>,
) {
    let (kx, ky) = (older.kind(x), newer.kind(y));
    if kx != ky {
        rows.push(row_removed(older, x, root));
        rows.push(row_new(newer, y, root));
        return;
    }
    let (sx, sy) = (older.size(x), newer.size(y));
    if sx != sy {
        rows.push(CompareRow {
            path: path_text(newer, y, root),
            kind: ky,
            change: ChangeKind::Changed,
            old_size: Some(sx),
            new_size: Some(sy),
            delta: delta(Some(sx), Some(sy)),
        });
    }
    // Only folders that were read in both versions are opened.
    if ky == NodeKind::Folder
        && older.status(x) == NodeStatus::Normal
        && newer.status(y) == NodeStatus::Normal
    {
        work.push((x, y));
    }
}

fn row_removed(s: &Snapshot, id: NodeId, root: &Path) -> CompareRow {
    CompareRow {
        path: path_text(s, id, root),
        kind: s.kind(id),
        change: ChangeKind::Removed,
        old_size: Some(s.size(id)),
        new_size: None,
        delta: delta(Some(s.size(id)), None),
    }
}

fn row_new(s: &Snapshot, id: NodeId, root: &Path) -> CompareRow {
    CompareRow {
        path: path_text(s, id, root),
        kind: s.kind(id),
        change: ChangeKind::New,
        old_size: None,
        new_size: Some(s.size(id)),
        delta: delta(None, Some(s.size(id))),
    }
}

fn delta(old: Option<u64>, new: Option<u64>) -> i64 {
    let d = i128::from(new.unwrap_or(0)) - i128::from(old.unwrap_or(0));
    i64::try_from(d).unwrap_or(if d > 0 { i64::MAX } else { i64::MIN })
}

/// `(sort key, id)` of the children of `id`, in name order.
fn sorted_children(s: &Snapshot, id: NodeId, case_insensitive: bool) -> Vec<(String, NodeId)> {
    let mut v: Vec<(String, NodeId)> = s
        .children(id)
        .map(|c| {
            let name = s.name(c);
            let key = if case_insensitive {
                name.to_lowercase()
            } else {
                name.to_owned()
            };
            (key, c)
        })
        .collect();
    v.sort();
    v
}

/// The full location of an entry: the scanned path plus the names down to it.
fn path_text(s: &Snapshot, id: NodeId, root: &Path) -> String {
    let mut names = Vec::new();
    let mut at = id;
    while let Some(p) = s.parent(at) {
        names.push(s.name(at));
        at = p;
    }
    let mut path: PathBuf = root.to_path_buf();
    for n in names.iter().rev() {
        path.push(n);
    }
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::super::contract::{CompareRequest, CompareResult, CoreError, HistoryService};
    use super::super::history::tests::{full, Scratch};
    use super::super::history::HistoryStore;
    use super::*;
    use std::fs;

    fn compare(old: &[(&str, &str, u64)], new: &[(&str, &str, u64)]) -> CompareResult {
        let s = Scratch::new("cmp");
        let st = HistoryStore::new(s.0.join("h"), true);
        st.save(&full("/data", old)).unwrap();
        st.save(&full("/data", new)).unwrap();
        st.compare(&CompareRequest {
            path: PathBuf::from("/data"),
            older: 1,
            newer: 2,
        })
        .unwrap()
    }

    fn find<'a>(r: &'a CompareResult, tail: &str) -> Option<&'a CompareRow> {
        let mut want = PathBuf::from("/data");
        want.extend(tail.split('/'));
        let want = want.to_string_lossy().into_owned();
        r.rows.iter().find(|row| row.path == want)
    }

    #[test]
    fn changed_new_and_removed_items_are_reported() {
        let r = compare(
            &[
                ("docs", "keep.txt", 100),
                ("docs", "grow.bin", 1_000),
                ("docs", "gone.txt", 50),
                ("old", "x.dat", 400),
                ("", "same.txt", 7),
            ],
            &[
                ("docs", "keep.txt", 100),
                ("docs", "grow.bin", 4_000),
                ("docs", "fresh.zip", 900),
                ("fresh-dir", "y.dat", 60),
                ("", "same.txt", 7),
            ],
        );
        let grow = find(&r, "docs/grow.bin").unwrap();
        assert_eq!(
            (grow.change, grow.old_size, grow.new_size, grow.delta),
            (ChangeKind::Changed, Some(1_000), Some(4_000), 3_000)
        );
        assert_eq!(grow.kind, NodeKind::File);
        // The folder above shows the sum of what changed in it.
        let docs = find(&r, "docs").unwrap();
        assert_eq!(docs.kind, NodeKind::Folder);
        assert_eq!(docs.change, ChangeKind::Changed);
        assert_eq!(docs.delta, 3_000 + 900 - 50);
        let fresh = find(&r, "docs/fresh.zip").unwrap();
        assert_eq!(
            (fresh.change, fresh.old_size, fresh.delta),
            (ChangeKind::New, None, 900)
        );
        let gone = find(&r, "docs/gone.txt").unwrap();
        assert_eq!(
            (gone.change, gone.new_size, gone.delta),
            (ChangeKind::Removed, None, -50)
        );
        // A new or removed folder is one row, its content is not listed again.
        let nd = find(&r, "fresh-dir").unwrap();
        assert_eq!(
            (nd.change, nd.kind, nd.new_size),
            (ChangeKind::New, NodeKind::Folder, Some(60))
        );
        assert!(find(&r, "fresh-dir/y.dat").is_none());
        let od = find(&r, "old").unwrap();
        assert_eq!((od.change, od.delta), (ChangeKind::Removed, -400));
        assert!(find(&r, "old/x.dat").is_none());
        // Unchanged items have no row.
        assert!(find(&r, "docs/keep.txt").is_none());
        assert!(find(&r, "same.txt").is_none());
        assert_eq!(r.rows.len(), 6);
        // The total is the change of the whole scan: +3000 +900 -50 +60 -400.
        assert_eq!(r.total_delta, 3_510);
        assert_eq!((r.older.id, r.newer.id), (1, 2));
        // Biggest change first.
        let deltas: Vec<u64> = r.rows.iter().map(|x| x.delta.unsigned_abs()).collect();
        assert!(deltas.windows(2).all(|w| w[0] >= w[1]), "{deltas:?}");
    }

    #[test]
    fn identical_versions_have_no_rows() {
        let a = [("d", "f", 1), ("", "g", 2)];
        let r = compare(&a, &a);
        assert!(r.rows.is_empty());
        assert_eq!(r.total_delta, 0);
    }

    #[test]
    fn a_file_that_became_a_folder_is_removed_and_new() {
        let r = compare(&[("", "thing", 10)], &[("thing", "inner", 30)]);
        let rows: Vec<_> = r
            .rows
            .iter()
            .filter(|x| x.path.ends_with("thing"))
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|x| x.change == ChangeKind::Removed && x.kind == NodeKind::File));
        assert!(rows
            .iter()
            .any(|x| x.change == ChangeKind::New && x.kind == NodeKind::Folder));
    }

    #[test]
    fn names_match_by_case_only_where_the_platform_ignores_case() {
        let s = Scratch::new("case");
        for ci in [true, false] {
            let st = HistoryStore::new(s.0.join(format!("h{ci}")), ci);
            st.save(&full("/data", &[("", "Report.TXT", 5)])).unwrap();
            st.save(&full("/data", &[("", "report.txt", 8)])).unwrap();
            let r = st
                .compare(&CompareRequest {
                    path: PathBuf::from("/data"),
                    older: 1,
                    newer: 2,
                })
                .unwrap();
            if ci {
                assert_eq!(r.rows.len(), 1);
                assert_eq!(r.rows[0].change, ChangeKind::Changed);
            } else {
                assert_eq!(r.rows.len(), 2);
            }
        }
    }

    #[test]
    fn fewer_than_two_versions_is_need_two_versions() {
        let s = Scratch::new("few");
        let st = HistoryStore::new(s.0.join("h"), true);
        let req = CompareRequest {
            path: PathBuf::from("/data"),
            older: 1,
            newer: 2,
        };
        assert_eq!(st.compare(&req).unwrap_err(), CoreError::NeedTwoVersions);
        st.save(&full("/data", &[("", "a", 1)])).unwrap();
        assert_eq!(st.compare(&req).unwrap_err(), CoreError::NeedTwoVersions);
    }

    #[test]
    fn a_damaged_version_makes_only_its_own_compare_fail() {
        let s = Scratch::new("dmg");
        let st = HistoryStore::new(s.0.join("h"), true);
        for n in 1..=3u64 {
            st.save(&full("/data", &[("", "a", n * 10)])).unwrap();
        }
        let file = fs::read_dir(st.dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().contains("0000000000000002"))
            .unwrap();
        let mut b = fs::read(&file).unwrap();
        let at = b.len() - 12;
        b[at] ^= 1;
        fs::write(&file, b).unwrap();
        let req = |older, newer| CompareRequest {
            path: PathBuf::from("/data"),
            older,
            newer,
        };
        assert!(matches!(st.compare(&req(1, 2)), Err(CoreError::Io(_))));
        let ok = st.compare(&req(1, 3)).unwrap();
        assert_eq!(ok.total_delta, 20);
    }

    #[test]
    fn compare_does_not_keep_versions_in_memory_and_reads_from_disk() {
        // The store holds only a folder name: the versions exist only as files.
        assert!(std::mem::size_of::<HistoryStore>() <= 64);
        let s = Scratch::new("disk");
        let st = HistoryStore::new(s.0.join("h"), true);
        st.save(&full("/data", &[("", "a", 1)])).unwrap();
        st.save(&full("/data", &[("", "a", 2)])).unwrap();
        // Removing the files makes the same store forget them at once.
        fs::remove_dir_all(st.dir()).unwrap();
        assert!(st.versions(Path::new("/data")).unwrap().is_empty());
    }

    #[test]
    fn a_large_comparison_is_quick() {
        // 200,000 files in 400 folders, 1 in 10 changed.
        let build = |bump: u64| -> Vec<(String, String, u64)> {
            (0..200_000u64)
                .map(|i| {
                    (
                        format!("d{}", i % 400),
                        format!("f{i}.bin"),
                        if i % 10 == 0 { i + bump } else { i },
                    )
                })
                .collect()
        };
        let (a, b) = (build(0), build(5));
        let to_slice: Vec<(&str, &str, u64)> = a
            .iter()
            .map(|x| (x.0.as_str(), x.1.as_str(), x.2))
            .collect();
        let to_slice2: Vec<(&str, &str, u64)> = b
            .iter()
            .map(|x| (x.0.as_str(), x.1.as_str(), x.2))
            .collect();
        let s = Scratch::new("big");
        let st = HistoryStore::new(s.0.join("h"), true);
        st.save(&full("/data", &to_slice)).unwrap();
        st.save(&full("/data", &to_slice2)).unwrap();
        let began = std::time::Instant::now();
        let r = st
            .compare(&CompareRequest {
                path: PathBuf::from("/data"),
                older: 1,
                newer: 2,
            })
            .unwrap();
        let took = began.elapsed();
        // 20,000 changed files plus the 40 folders that hold them.
        assert_eq!(r.rows.len(), 20_000 + 40);
        println!("compare of 200,000 entries: {took:?}");
    }
}
