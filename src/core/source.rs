//! The [`ResultsSource`] of a finished scan tree.
//!
//! B5 needs a source to hand out with `ScanEvent::ItemFinished`. It answers everything that is a
//! plain read of the tree (summary, node, full path, breadcrumb, memory). Search, sort and
//! filter (`query` and `rows`) come from the engine in `query.rs` (task B9).

use std::ops::Range;
use std::sync::Arc;

use super::contract::{
    CancelFlag, CoreError, Crumb, NodeId, NodeInfo, QueryRequest, QueryView, ResultSummary,
    ResultsSource, Row,
};
use super::query::{self, QueryIndex};
use super::tree::ScanTree;

/// A finished tree behind the results contract.
pub struct TreeSource {
    tree: Arc<ScanTree>,
    index: Arc<QueryIndex>,
}

impl TreeSource {
    pub fn new(tree: ScanTree) -> Self {
        let tree = Arc::new(tree);
        let index = Arc::new(QueryIndex::new());
        // Build the sort orders now, off the calling thread, so the first search is fast
        // (AC-7.4). A query that arrives earlier builds what it needs itself.
        {
            let (tree, index) = (Arc::clone(&tree), Arc::clone(&index));
            std::thread::spawn(move || index.warm_up(&*tree));
        }
        Self { tree, index }
    }

    /// The tree itself, for code that reads it directly.
    pub fn tree(&self) -> &Arc<ScanTree> {
        &self.tree
    }
}

impl ResultsSource for TreeSource {
    fn summary(&self) -> ResultSummary {
        self.tree.summary()
    }

    fn node(&self, id: NodeId) -> Option<NodeInfo> {
        self.tree.info(id)
    }

    fn full_path(&self, id: NodeId) -> Option<String> {
        self.tree.full_path(id)
    }

    fn breadcrumb(&self, id: NodeId) -> Vec<Crumb> {
        self.tree.breadcrumb(id)
    }

    fn query(&self, request: &QueryRequest, cancel: &CancelFlag) -> Result<QueryView, CoreError> {
        self.index.query(&*self.tree, request, cancel)
    }

    fn rows(&self, view: &QueryView, range: Range<usize>) -> Vec<Row> {
        query::rows(&*self.tree, view, range)
    }

    fn memory_bytes(&self) -> u64 {
        self.tree.memory_bytes() + self.index.memory_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{
        NodeStatus, QueryRunner, ScanKind, ScanMode, SortDirection, SortKey,
    };
    use crate::core::tree::{FinishInfo, NewEntry, ScanTree};
    use std::ffi::OsStr;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn source() -> Arc<TreeSource> {
        let mut t = ScanTree::new(
            "/r".into(),
            ScanKind::Full,
            ScanMode::Normal,
            false,
            None,
            8,
        );
        t.add_children(
            0,
            &[
                NewEntry::file(OsStr::new("one.txt"), 1, 0, None),
                NewEntry::file(OsStr::new("Two.TXT"), 2, 0, None),
                NewEntry::skipped_folder(OsStr::new("proc"), NodeStatus::SkippedProtected, None),
                NewEntry::skipped_folder(OsStr::new("loop"), NodeStatus::SkippedLoop, None),
                NewEntry::skipped_folder(OsStr::new("cloud"), NodeStatus::SkippedCloud, None),
                NewEntry::folder(OsStr::new("locked"), None),
            ],
        )
        .unwrap();
        t.mark_status(6, NodeStatus::NoAccess).unwrap();
        t.finish(FinishInfo::complete(Duration::from_secs(1)));
        Arc::new(TreeSource::new(t))
    }

    #[test]
    fn summary_counts_no_access_and_skipped_folders() {
        let s = source().summary();
        assert_eq!(s.no_access_count, 1);
        assert_eq!(s.skipped_count, 3);
    }

    #[test]
    fn tree_source_answers_queries_and_rows() {
        let src = source();
        let mut q = QueryRequest::new(0);
        q.search = "TXT".into();
        q.sort = SortKey::Size;
        q.direction = SortDirection::Descending;
        let view = src.query(&q, &CancelFlag::new()).unwrap();
        assert!(view.flat);
        let rows = src.rows(&view, 0..10);
        let names: Vec<_> = rows.iter().map(|r| r.info.name.as_str()).collect();
        assert_eq!(names, ["Two.TXT", "one.txt"]);
        assert!(rows.iter().all(|r| r.depth == 0));
        // Tree mode lists all six children.
        let view = src
            .query(&QueryRequest::new(0), &CancelFlag::new())
            .unwrap();
        assert_eq!(view.len(), 6);
        assert!(src.memory_bytes() >= src.tree().memory_bytes());
    }

    #[test]
    fn runner_gives_the_newest_request_the_last_word_on_a_tree_source() {
        let src: Arc<dyn ResultsSource> = source();
        let mut runner = QueryRunner::new();
        let (tx, rx) = channel();
        let mut last = 0;
        for text in ["o", "on", "one"] {
            let mut q = QueryRequest::new(0);
            q.search = text.into();
            last = runner.submit(Arc::clone(&src), q, tx.clone());
        }
        let mut newest = None;
        while newest.is_none() {
            let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if reply.request_id == last {
                newest = Some(reply);
            }
        }
        let view = newest.unwrap().result.unwrap();
        assert_eq!(view.request_id, last);
        assert_eq!(view.len(), 1); // only "one.txt"
    }
}
