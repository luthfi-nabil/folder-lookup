//! The query engine (task B9): search by name, sort, size filter and tree or flat list.
//!
//! One engine serves every result: the real [`ScanTree`](super::tree::ScanTree) behind
//! `TreeSource` and the generated `FakeTree`. Both give read access through [`QueryData`].
//!
//! Speed (AC-7.4, under 300 ms on 1,000,000 entries): nothing is sorted per query.
//!
//! * [`QueryIndex`] keeps the lowercase form of every name and, per sort key (name, size,
//!   item count, date), the ids of all entries in ascending order. Each is built once, at the
//!   end of the scan ([`QueryIndex::warm_up`], four threads) or on first use.
//! * A flat query (search or size filter on) walks the order of the chosen key, forwards or
//!   backwards, and keeps the entries that match. The result comes out already sorted. With
//!   size order and a size filter the walk starts and ends by binary search.
//! * A tree query sorts only the children of the folders that are open. A folder with very
//!   many children takes them from the global order instead of sorting them again.
//!
//! Matching is plain string work: a lowercase copy of the name contains the lowercase search
//! text. No scoring, no fuzzy rules, no models.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::OnceLock;

use super::contract::{
    CancelFlag, CoreError, NodeId, NodeInfo, QueryRequest, QueryView, Row, SortDirection, SortKey,
};

/// Read access to a result, as the engine needs it. Ids are `0..entry_count()`, the root is
/// `0`, a parent id is always below its children's ids and the children of a folder have
/// consecutive ids. Out-of-range ids are not allowed (the engine checks the request first).
pub trait QueryData: Sync {
    /// Number of entries, root included.
    fn entry_count(&self) -> usize;
    fn parent_of(&self, id: NodeId) -> NodeId;
    fn children_of(&self, id: NodeId) -> Range<NodeId>;
    fn name_of(&self, id: NodeId) -> &str;
    fn size_of(&self, id: NodeId) -> u64;
    fn items_of(&self, id: NodeId) -> u64;
    /// UTC seconds, or `i64::MIN` when unknown (sorts first).
    fn modified_of(&self, id: NodeId) -> i64;
    fn node_info(&self, id: NodeId) -> Option<NodeInfo>;
}

/// Names are checked for the cancel flag every this many entries.
const CHECK_EVERY: usize = 4096;
/// A folder with more children than this takes them from the global order (when it exists).
const BIG_FOLDER: usize = 20_000;

/// Lowercase copy of every name in one string.
struct LowerNames {
    text: String,
    /// `start[i]..start[i + 1]` is the lowercase name of entry `i`.
    start: Vec<u32>,
}

impl LowerNames {
    fn build<T: QueryData>(t: &T) -> Self {
        let n = t.entry_count();
        let parts = parallel_parts(n);
        let chunk = n.div_ceil(parts).max(1);
        // Each thread lowercases one run of ids; the runs are joined in id order afterwards.
        let pieces: Vec<(String, Vec<u32>)> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..n)
                .step_by(chunk)
                .map(|from| {
                    let to = (from + chunk).min(n);
                    s.spawn(move || {
                        let mut text = String::new();
                        let mut start = Vec::with_capacity(to - from);
                        for id in from as NodeId..to as NodeId {
                            start.push(text.len() as u32);
                            text.extend(t.name_of(id).chars().flat_map(char::to_lowercase));
                        }
                        (text, start)
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut text = String::with_capacity(pieces.iter().map(|p| p.0.len()).sum());
        let mut start = Vec::with_capacity(n + 1);
        for (piece, offsets) in pieces {
            let base = text.len() as u32;
            start.extend(offsets.into_iter().map(|o| o + base));
            text.push_str(&piece);
        }
        start.push(text.len() as u32);
        Self { text, start }
    }

    #[inline]
    fn get(&self, id: NodeId) -> &str {
        let i = id as usize;
        &self.text[self.start[i] as usize..self.start[i + 1] as usize]
    }
}

fn lowercase(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

fn key_slot(key: SortKey) -> usize {
    match key {
        SortKey::Name => 0,
        SortKey::Size => 1,
        SortKey::ItemCount => 2,
        SortKey::Modified => 3,
    }
}

/// What the index of one result is expected to hold per entry once it is fully built: four
/// orders of 4 bytes, one 4-byte name offset and about 16 bytes of lowercase name (about 35 MB
/// per million entries, measured by `index memory` in the query benchmark). The scan counts
/// this against the memory cap before the index exists (N2).
pub const INDEX_BYTES_PER_ENTRY: u64 = 36;

/// Above this many entries `warm_up` builds the four orders one after another. Each build
/// holds a sort buffer and a merge copy (about 32 bytes per entry), so four at once would add
/// about 128 bytes per entry on top of the result at peak.
const SEQUENTIAL_WARM_UP_ABOVE: usize = 1_000_000;

/// Precomputed names and sort orders of one result. Build it with [`QueryIndex::new`]; it fills
/// itself on first use or all at once with [`warm_up`](Self::warm_up). It does not own the
/// result, so every call takes the result as `t`; always pass the same one.
#[derive(Default)]
pub struct QueryIndex {
    lower: OnceLock<LowerNames>,
    /// Ids `1..n` in ascending order of each key (name, size, items, date), ties by id.
    orders: [OnceLock<Vec<NodeId>>; 4],
}

impl QueryIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the lowercase names and the four orders now (the orders on four threads).
    /// Call it once the result is final, on a background thread.
    pub fn warm_up<T: QueryData>(&self, t: &T) {
        let lower = self.lower(t);
        let keys = [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ];
        if t.entry_count() > SEQUENTIAL_WARM_UP_ABOVE {
            // Large result: one order at a time keeps the transient memory of the sort small.
            // Each sort is still parallel inside.
            for key in keys {
                self.order(t, lower, key);
            }
            return;
        }
        std::thread::scope(|s| {
            for key in keys {
                s.spawn(move || {
                    self.order(t, lower, key);
                });
            }
        });
    }

    /// True when the order of `key` is already built.
    pub fn is_ready(&self, key: SortKey) -> bool {
        self.orders[key_slot(key)].get().is_some()
    }

    /// Memory held by the index right now.
    pub fn memory_bytes(&self) -> u64 {
        let mut total = 0u64;
        if let Some(l) = self.lower.get() {
            total += l.text.len() as u64 + 4 * l.start.len() as u64;
        }
        for o in &self.orders {
            if let Some(v) = o.get() {
                total += 4 * v.len() as u64;
            }
        }
        total
    }

    fn lower<T: QueryData>(&self, t: &T) -> &LowerNames {
        self.lower.get_or_init(|| LowerNames::build(t))
    }

    fn order<T: QueryData>(&self, t: &T, lower: &LowerNames, key: SortKey) -> &[NodeId] {
        self.orders[key_slot(key)].get_or_init(|| build_order(t, lower, key))
    }

    /// Runs one request (AC-7.1 to AC-7.4, AC-7.6). Returns `Err(Cancelled)` when `cancel` is
    /// set while it works.
    pub fn query<T: QueryData>(
        &self,
        t: &T,
        req: &QueryRequest,
        cancel: &CancelFlag,
    ) -> Result<QueryView, CoreError> {
        if req.root as usize >= t.entry_count() {
            return Err(CoreError::UnknownNode(req.root));
        }
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        let flat = req.is_flat();
        let (ids, depths) = if flat {
            (self.flat(t, req, cancel)?, Vec::new())
        } else {
            self.tree(t, req, cancel)?
        };
        Ok(QueryView {
            request_id: req.id,
            flat,
            ids,
            depths,
            expanded: req.expanded.clone(),
        })
    }

    fn flat<T: QueryData>(
        &self,
        t: &T,
        req: &QueryRequest,
        cancel: &CancelFlag,
    ) -> Result<Vec<NodeId>, CoreError> {
        let lower = self.lower(t);
        let order = self.order(t, lower, req.sort);
        // With size order and a size filter, the matching part is one slice.
        let order = if req.sort == SortKey::Size && req.size.is_active() {
            let lo = req
                .size
                .min
                .map_or(0, |m| order.partition_point(|&id| t.size_of(id) < m));
            let hi = req.size.max.map_or(order.len(), |m| {
                order.partition_point(|&id| t.size_of(id) <= m)
            });
            &order[lo..hi.max(lo)]
        } else {
            order
        };
        let needle = lowercase(&req.search);
        let keep = |id: NodeId| -> bool {
            (req.size.matches(t.size_of(id)))
                && (needle.is_empty() || lower.get(id).contains(needle.as_str()))
                && (req.root == 0 || is_under(t, id, req.root))
        };
        match req.direction {
            SortDirection::Ascending => collect(order.iter(), keep, cancel),
            SortDirection::Descending => collect(order.iter().rev(), keep, cancel),
        }
    }

    #[allow(clippy::type_complexity)]
    fn tree<T: QueryData>(
        &self,
        t: &T,
        req: &QueryRequest,
        cancel: &CancelFlag,
    ) -> Result<(Vec<NodeId>, Vec<u16>), CoreError> {
        let mut ids = Vec::new();
        let mut depths = Vec::new();
        let mut stack: Vec<(NodeId, u16)> = self
            .sorted_children(t, req.root, req.sort, req.direction, cancel)?
            .into_iter()
            .rev()
            .map(|c| (c, 0))
            .collect();
        while let Some((id, d)) = stack.pop() {
            if ids.len() % CHECK_EVERY == 0 && cancel.is_cancelled() {
                return Err(CoreError::Cancelled);
            }
            ids.push(id);
            depths.push(d);
            if req.expanded.contains(&id) && !t.children_of(id).is_empty() {
                let kids = self.sorted_children(t, id, req.sort, req.direction, cancel)?;
                stack.extend(kids.into_iter().rev().map(|c| (c, d + 1)));
            }
        }
        Ok((ids, depths))
    }

    /// The children of `folder` in the requested order.
    fn sorted_children<T: QueryData>(
        &self,
        t: &T,
        folder: NodeId,
        key: SortKey,
        dir: SortDirection,
        cancel: &CancelFlag,
    ) -> Result<Vec<NodeId>, CoreError> {
        let kids = t.children_of(folder);
        if kids.len() > BIG_FOLDER && self.is_ready(key) {
            // Walk the global order once and keep the children of this folder.
            let order = self.order(t, self.lower(t), key);
            let keep = |id: NodeId| t.parent_of(id) == folder;
            return match dir {
                SortDirection::Ascending => collect(order.iter(), keep, cancel),
                SortDirection::Descending => collect(order.iter().rev(), keep, cancel),
            };
        }
        let lower = (key == SortKey::Name).then(|| self.lower(t));
        let mut v: Vec<NodeId> = kids.collect();
        let asc = |a: &NodeId, b: &NodeId| -> Ordering {
            let o = match key {
                SortKey::Name => lower.map_or(Ordering::Equal, |l| l.get(*a).cmp(l.get(*b))),
                SortKey::Size => t.size_of(*a).cmp(&t.size_of(*b)),
                SortKey::ItemCount => t.items_of(*a).cmp(&t.items_of(*b)),
                SortKey::Modified => t.modified_of(*a).cmp(&t.modified_of(*b)),
            };
            o.then(a.cmp(b))
        };
        match dir {
            SortDirection::Ascending => v.sort_unstable_by(asc),
            SortDirection::Descending => v.sort_unstable_by(|a, b| asc(b, a)),
        }
        Ok(v)
    }
}

/// Keeps the ids of `it` that `keep` accepts, checking `cancel` now and then.
fn collect<'a, I, F>(it: I, keep: F, cancel: &CancelFlag) -> Result<Vec<NodeId>, CoreError>
where
    I: Iterator<Item = &'a NodeId>,
    F: Fn(NodeId) -> bool,
{
    let mut out = Vec::new();
    for (n, &id) in it.enumerate() {
        if n % CHECK_EVERY == 0 && cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }
        if keep(id) {
            out.push(id);
        }
    }
    Ok(out)
}

fn is_under<T: QueryData>(t: &T, mut id: NodeId, root: NodeId) -> bool {
    loop {
        if id == root {
            return true;
        }
        if id == 0 {
            return false;
        }
        id = t.parent_of(id);
    }
}

/// How many threads a build of `n` entries uses: one below 50,000 entries (not worth a thread),
/// otherwise up to 4 (the machine's cores permitting).
fn parallel_parts(n: usize) -> usize {
    if n < 50_000 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, |p| p.get())
        .clamp(1, 4)
}

/// Sorts `v` by `cmp` (a total order, so the result does not depend on the thread count): runs
/// are sorted on separate threads, then merged pairwise.
fn parallel_sort<T, F>(v: &mut Vec<T>, cmp: F)
where
    T: Copy + Send + Sync,
    F: Fn(&T, &T) -> std::cmp::Ordering + Sync,
{
    let parts = parallel_parts(v.len());
    if parts == 1 {
        v.sort_unstable_by(|a, b| cmp(a, b));
        return;
    }
    let chunk = v.len().div_ceil(parts);
    let cmp = &cmp;
    std::thread::scope(|s| {
        for run in v.chunks_mut(chunk) {
            s.spawn(move || run.sort_unstable_by(|a, b| cmp(a, b)));
        }
    });
    // Merge runs of `width` into runs of `2 * width` until one run is left.
    let mut width = chunk;
    let mut from = std::mem::take(v);
    let mut to = Vec::with_capacity(from.len());
    while width < from.len() {
        let pairs: Vec<(&[T], &[T])> = from
            .chunks(2 * width)
            .map(|c| c.split_at(width.min(c.len())))
            .collect();
        let mut outs: Vec<&mut [T]> = Vec::new();
        to.clear();
        to.extend_from_slice(&from);
        let mut rest: &mut [T] = &mut to;
        for (a, b) in &pairs {
            let (head, tail) = rest.split_at_mut(a.len() + b.len());
            outs.push(head);
            rest = tail;
        }
        std::thread::scope(|s| {
            for ((a, b), out) in pairs.iter().zip(outs) {
                s.spawn(move || merge_into(a, b, out, cmp));
            }
        });
        std::mem::swap(&mut from, &mut to);
        width *= 2;
    }
    *v = from;
}

fn merge_into<T: Copy, F: Fn(&T, &T) -> std::cmp::Ordering>(
    a: &[T],
    b: &[T],
    out: &mut [T],
    cmp: &F,
) {
    let (mut i, mut j) = (0, 0);
    for slot in out.iter_mut() {
        if j >= b.len() || (i < a.len() && cmp(&a[i], &b[j]) != std::cmp::Ordering::Greater) {
            *slot = a[i];
            i += 1;
        } else {
            *slot = b[j];
            j += 1;
        }
    }
}

/// Ids `1..n` sorted ascending by `key`; ties by id.
fn build_order<T: QueryData>(t: &T, lower: &LowerNames, key: SortKey) -> Vec<NodeId> {
    let n = t.entry_count() as NodeId;
    // A fixed-size sort key plus the id keeps the sort in cache. For names the key is the first
    // 8 bytes of the lowercase name; the full name is compared only when those are equal.
    let mut keyed: Vec<(u64, NodeId)> = (1..n)
        .map(|id| {
            let k = match key {
                SortKey::Name => name_prefix(lower.get(id)),
                SortKey::Size => t.size_of(id),
                SortKey::ItemCount => t.items_of(id),
                // Flip the sign bit so that i64 order becomes u64 order.
                SortKey::Modified => (t.modified_of(id) as u64) ^ (1 << 63),
            };
            (k, id)
        })
        .collect();
    if key == SortKey::Name {
        parallel_sort(&mut keyed, |a, b| {
            a.0.cmp(&b.0)
                .then_with(|| lower.get(a.1).cmp(lower.get(b.1)))
                .then(a.1.cmp(&b.1))
        });
    } else {
        parallel_sort(&mut keyed, |a, b| a.cmp(b));
    }
    keyed.into_iter().map(|(_, id)| id).collect()
}

/// First 8 bytes of `s`, big-endian, zero padded: the order of these numbers is the order of
/// the byte strings as far as the first 8 bytes tell.
fn name_prefix(s: &str) -> u64 {
    let mut b = [0u8; 8];
    let src = s.as_bytes();
    let n = src.len().min(8);
    b[..n].copy_from_slice(&src[..n]);
    u64::from_be_bytes(b)
}

/// The rows of `view` in `range` (clamped), with indent, open state and share of the parent.
pub fn rows<T: QueryData>(t: &T, view: &QueryView, range: Range<usize>) -> Vec<Row> {
    let end = range.end.min(view.ids.len());
    let start = range.start.min(end);
    (start..end)
        .filter_map(|r| {
            let id = view.ids[r];
            if id as usize >= t.entry_count() {
                return None;
            }
            let info = t.node_info(id)?;
            let parent_size = t.size_of(t.parent_of(id));
            let percent = if id == 0 || parent_size == 0 {
                0.0
            } else {
                (t.size_of(id) as f64 / parent_size as f64) as f32
            };
            Some(Row {
                depth: if view.flat {
                    0
                } else {
                    view.depths.get(r).copied().unwrap_or(0)
                },
                expanded: !view.flat && view.expanded.contains(&id),
                has_children: !t.children_of(id).is_empty(),
                percent_of_parent: percent,
                info,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{ResultsSource, ScanKind, ScanMode, SizeFilter};
    use crate::core::fake::{FakeOptions, FakeTree};
    use crate::core::tree::{FinishInfo, NewEntry, ScanTree};
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::time::{Duration, Instant};

    /// Small tree:
    /// root: Alpha(dir: b.txt 10, A.TXT 5, sub(dir: deep.log 7)), zeta.bin 100, beta.txt 10, ünï.dat 1
    fn small() -> ScanTree {
        let mut t = ScanTree::new(
            "/data".into(),
            ScanKind::Full,
            ScanMode::Performance,
            false,
            Some(1),
            16,
        );
        let r = t
            .add_children(
                0,
                &[
                    NewEntry::folder(OsStr::new("Alpha"), Some(10)),
                    NewEntry::file(OsStr::new("zeta.bin"), 100, 4096, Some(30)),
                    NewEntry::file(OsStr::new("beta.txt"), 10, 4096, None),
                    NewEntry::file(OsStr::new("ÜNÏ.dat"), 1, 4096, Some(20)),
                ],
            )
            .unwrap();
        let alpha = r.start;
        let k = t
            .add_children(
                alpha,
                &[
                    NewEntry::file(OsStr::new("b.txt"), 10, 4096, Some(11)),
                    NewEntry::file(OsStr::new("A.TXT"), 5, 4096, Some(12)),
                    NewEntry::folder(OsStr::new("sub"), Some(13)),
                ],
            )
            .unwrap();
        t.add_children(
            k.start + 2,
            &[NewEntry::file(OsStr::new("deep.log"), 7, 4096, Some(14))],
        )
        .unwrap();
        t.finish(FinishInfo::complete(Duration::from_secs(1)));
        t
    }

    fn names(t: &ScanTree, v: &QueryView) -> Vec<String> {
        v.ids
            .iter()
            .map(|&i| t.name(i).unwrap().to_owned())
            .collect()
    }

    fn run(t: &ScanTree, idx: &QueryIndex, f: impl FnOnce(&mut QueryRequest)) -> QueryView {
        let mut r = QueryRequest::new(0);
        f(&mut r);
        idx.query(t, &r, &CancelFlag::new()).unwrap()
    }

    #[test]
    fn search_is_case_insensitive_substring() {
        let t = small();
        let idx = QueryIndex::new();
        let v = run(&t, &idx, |r| r.search = "TXT".into());
        assert!(v.flat);
        assert_eq!(names(&t, &v), ["A.TXT", "b.txt", "beta.txt"]);
        let v = run(&t, &idx, |r| r.search = "ünï".into());
        assert_eq!(names(&t, &v), ["ÜNÏ.dat"]);
        // Plain substring, no fuzzy matching: letters in order but not adjacent do not match.
        let v = run(&t, &idx, |r| r.search = "bt".into());
        assert!(v.is_empty());
    }

    #[test]
    fn all_sort_keys_both_directions() {
        let t = small();
        let idx = QueryIndex::new();
        let flat = |r: &mut QueryRequest| r.size.min = Some(0);
        let v = run(&t, &idx, |r| {
            flat(r);
            r.sort = SortKey::Name;
        });
        assert_eq!(
            names(&t, &v),
            [
                "A.TXT",
                "Alpha",
                "b.txt",
                "beta.txt",
                "deep.log",
                "sub",
                "zeta.bin",
                "ÜNÏ.dat"
            ]
        );
        let v = run(&t, &idx, |r| {
            flat(r);
            r.sort = SortKey::Name;
            r.direction = SortDirection::Descending;
        });
        assert_eq!(names(&t, &v).first().unwrap(), "ÜNÏ.dat");
        let v = run(&t, &idx, |r| {
            flat(r);
            r.sort = SortKey::Size;
            r.direction = SortDirection::Descending;
        });
        // Folder sizes: Alpha = 22, sub = 7.
        assert_eq!(
            names(&t, &v),
            [
                "zeta.bin",
                "Alpha",
                "b.txt",
                "beta.txt",
                "deep.log",
                "sub",
                "A.TXT",
                "ÜNÏ.dat"
            ]
        );
        let v = run(&t, &idx, |r| {
            flat(r);
            r.sort = SortKey::ItemCount;
            r.direction = SortDirection::Descending;
        });
        assert_eq!(names(&t, &v)[..2], ["Alpha", "sub"]);
        let v = run(&t, &idx, |r| {
            flat(r);
            r.sort = SortKey::Modified;
        });
        // Unknown date first, then ascending.
        assert_eq!(names(&t, &v)[0], "beta.txt");
        assert_eq!(names(&t, &v)[1], "Alpha");
        assert_eq!(names(&t, &v).last().unwrap(), "zeta.bin");
    }

    #[test]
    fn size_filter_bounds_are_inclusive_and_agree_for_every_sort_key() {
        let t = small();
        let idx = QueryIndex::new();
        for key in [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ] {
            let v = run(&t, &idx, |r| {
                r.sort = key;
                r.size = SizeFilter {
                    min: Some(7),
                    max: Some(10),
                };
            });
            let mut got = names(&t, &v);
            got.sort();
            assert_eq!(got, ["b.txt", "beta.txt", "deep.log", "sub"], "{key:?}");
        }
        let v = run(&t, &idx, |r| {
            r.size = SizeFilter {
                min: Some(1000),
                max: None,
            }
        });
        assert!(v.is_empty());
        // Maximum below minimum slice does not panic.
        let v = run(&t, &idx, |r| {
            r.sort = SortKey::Size;
            r.size = SizeFilter {
                min: Some(50),
                max: Some(10),
            }
        });
        assert!(v.is_empty());
    }

    #[test]
    fn search_and_filter_work_together_under_a_root() {
        let t = small();
        let idx = QueryIndex::new();
        let v = run(&t, &idx, |r| {
            r.search = "t".into();
            r.size = SizeFilter {
                min: Some(6),
                max: None,
            };
        });
        assert_eq!(names(&t, &v), ["b.txt", "beta.txt", "zeta.bin"]);
        let alpha = (1..t.len() as u32)
            .find(|&i| t.name(i) == Some("Alpha"))
            .unwrap();
        let v = run(&t, &idx, |r| {
            r.root = alpha;
            r.search = "t".into();
        });
        assert_eq!(names(&t, &v), ["A.TXT", "b.txt"]);
        let v = run(&t, &idx, |r| {
            r.root = alpha;
            r.search = "deep".into();
        });
        assert_eq!(names(&t, &v), ["deep.log"]);
    }

    #[test]
    fn tree_mode_lists_children_and_open_folders() {
        let t = small();
        let idx = QueryIndex::new();
        let v = run(&t, &idx, |_| {});
        assert!(!v.flat);
        assert_eq!(names(&t, &v), ["Alpha", "beta.txt", "zeta.bin", "ÜNÏ.dat"]);
        assert_eq!(v.depths, [0, 0, 0, 0]);
        let alpha = v.ids[0];
        let v = run(&t, &idx, |r| {
            r.expanded = HashSet::from([alpha]);
            r.sort = SortKey::Size;
            r.direction = SortDirection::Descending;
        });
        assert_eq!(
            names(&t, &v),
            [
                "zeta.bin",
                "Alpha",
                "b.txt",
                "sub",
                "A.TXT",
                "beta.txt",
                "ÜNÏ.dat"
            ]
        );
        assert_eq!(v.depths, [0, 0, 1, 1, 1, 0, 0]);
        // Closing the search brings the tree back (AC-7.6): flat while searching only.
        let v = run(&t, &idx, |r| r.search = "a".into());
        assert!(v.flat);
        let v = run(&t, &idx, |r| r.search.clear());
        assert!(!v.flat);
    }

    #[test]
    fn rows_have_depth_open_state_and_share_of_parent() {
        let t = small();
        let idx = QueryIndex::new();
        let v = run(&t, &idx, |_| {});
        let alpha = v.ids[0];
        let v = run(&t, &idx, |r| r.expanded = HashSet::from([alpha]));
        let rows = rows(&t, &v, 0..100);
        assert_eq!(rows.len(), v.len());
        assert!(rows[0].expanded && rows[0].has_children);
        assert_eq!(rows[1].depth, 1);
        // Alpha holds 22 of the 133 bytes.
        assert!((rows[0].percent_of_parent - 22.0 / 133.0).abs() < 1e-4);
        assert!(super::rows(&t, &v, 50..60).is_empty());
    }

    #[test]
    fn cancelled_query_stops_and_unknown_root_is_an_error() {
        let t = small();
        let idx = QueryIndex::new();
        let c = CancelFlag::new();
        c.cancel();
        assert_eq!(
            idx.query(&t, &QueryRequest::new(0), &c).unwrap_err(),
            CoreError::Cancelled
        );
        assert_eq!(
            idx.query(&t, &QueryRequest::new(999), &CancelFlag::new())
                .unwrap_err(),
            CoreError::UnknownNode(999)
        );
    }

    #[test]
    fn big_folder_uses_the_global_order_and_agrees_with_direct_sort() {
        // One folder with more than BIG_FOLDER children.
        let mut t = ScanTree::new(
            "/big".into(),
            ScanKind::Full,
            ScanMode::Performance,
            false,
            None,
            0,
        );
        let names: Vec<String> = (0..BIG_FOLDER + 500)
            .map(|i| format!("f{:05}", (i * 7919) % 30000))
            .collect();
        let entries: Vec<NewEntry> = names
            .iter()
            .enumerate()
            .map(|(i, n)| NewEntry::file(OsStr::new(n), (i % 97) as u64, 0, Some(i as i64)))
            .collect();
        t.add_children(0, &entries).unwrap();
        t.finish(FinishInfo::complete(Duration::from_secs(1)));
        let direct = QueryIndex::new();
        let warm = QueryIndex::new();
        warm.warm_up(&t);
        for key in [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ] {
            for dir in [SortDirection::Ascending, SortDirection::Descending] {
                let mut r = QueryRequest::new(0);
                r.sort = key;
                r.direction = dir;
                let a = direct.query(&t, &r, &CancelFlag::new()).unwrap();
                let b = warm.query(&t, &r, &CancelFlag::new()).unwrap();
                assert_eq!(a.ids, b.ids, "{key:?} {dir:?}");
            }
        }
    }

    #[test]
    fn warm_up_builds_every_order_and_counts_memory() {
        let t = small();
        let idx = QueryIndex::new();
        assert!(!idx.is_ready(SortKey::Name));
        assert_eq!(idx.memory_bytes(), 0);
        idx.warm_up(&t);
        for k in [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ] {
            assert!(idx.is_ready(k));
        }
        assert!(idx.memory_bytes() > 0);
        // N2: the per-entry figure the memory cap uses is not below the real index.
        let per_entry = idx.memory_bytes() / t_entries(&t);
        assert!(per_entry <= INDEX_BYTES_PER_ENTRY, "per entry {per_entry}");
    }

    fn t_entries<T: QueryData>(t: &T) -> u64 {
        t.entry_count() as u64
    }

    /// AC-7.4: search, sort and filter in under 300 ms on 1,000,000 entries. Prints the
    /// numbers (run with `--nocapture`). The limit asserted here is generous (the target
    /// machine's number is in the progress file); a debug build is not measured.
    #[test]
    fn million_entries_meet_the_time_limit() {
        let opts = FakeOptions {
            entries: 1_000_000,
            ..FakeOptions::default()
        };
        let t0 = Instant::now();
        let tree = FakeTree::generate(&opts);
        println!("generate + warm up (1,000,000 entries): {:?}", t0.elapsed());
        let cancel = CancelFlag::new();
        let src: &dyn ResultsSource = &tree;
        let mut worst = Duration::ZERO;
        let mut time = |label: &str, f: &dyn Fn(&mut QueryRequest)| {
            let mut r = QueryRequest::new(0);
            f(&mut r);
            let t = Instant::now();
            let v = src.query(&r, &cancel).unwrap();
            let e = t.elapsed();
            println!("{label}: {e:?} ({} rows)", v.len());
            worst = worst.max(e);
        };
        let all = |r: &mut QueryRequest| r.size.min = Some(0);
        for key in [
            SortKey::Name,
            SortKey::Size,
            SortKey::ItemCount,
            SortKey::Modified,
        ] {
            for dir in [SortDirection::Ascending, SortDirection::Descending] {
                time(&format!("flat all 1M, {key:?} {dir:?}"), &|r| {
                    all(r);
                    r.sort = key;
                    r.direction = dir;
                });
            }
        }
        time("search \"mp4\", name", &|r| r.search = "mp4".into());
        time("search \"a\", name", &|r| r.search = "a".into());
        time("search \"a\", size desc", &|r| {
            r.search = "a".into();
            r.sort = SortKey::Size;
            r.direction = SortDirection::Descending;
        });
        time("search \"a\" + size 1KB..1MB, date desc", &|r| {
            r.search = "a".into();
            r.sort = SortKey::Modified;
            r.direction = SortDirection::Descending;
            r.size = SizeFilter {
                min: Some(1024),
                max: Some(1 << 20),
            };
        });
        time("size 1MB.., size sort", &|r| {
            r.sort = SortKey::Size;
            r.size.min = Some(1 << 20);
        });
        time("size ..1KB, name sort", &|r| r.size.max = Some(1024));
        time("search \"zzzz\" (no match)", &|r| r.search = "zzzz".into());
        time("tree mode, root", &|_| {});
        println!("worst: {worst:?}");
        // Cold index (nothing built yet): the first query builds what it needs.
        let cold = QueryIndex::new();
        let mut r = QueryRequest::new(0);
        r.search = "mp4".into();
        let t = Instant::now();
        cold.query(&tree, &r, &cancel).unwrap();
        println!(
            "first query on a cold index (name order + lowercase names): {:?}",
            t.elapsed()
        );
        let t = Instant::now();
        cold.warm_up(&tree);
        println!("warm_up of the remaining three orders: {:?}", t.elapsed());
        println!("index memory: {} bytes", cold.memory_bytes());
        if !cfg!(debug_assertions) {
            assert!(worst < Duration::from_millis(300), "worst {worst:?}");
        }
    }
}
