//! The real [`ScanService`]: a queue of start points scanned one after another (task B7).
//!
//! [`RealScanService::start`] returns at once; a background thread then takes the start points in
//! order and, for each one:
//!
//! 1. checks the path (missing, unreadable or protected start points end as
//!    [`ScanEvent::ItemFailed`] and the queue moves on, AC-1.3, AC-5.4),
//! 2. sends [`ScanEvent::ItemStarted`] with the drive kind (AC-4.1),
//! 3. runs the full scan with the thread plan of its mode ([`modes::plan`]),
//! 4. sends [`ScanEvent::ItemFinished`] with the result, complete or partial.
//!
//! If the drive disappears during an item, that item ends as `Partial(Disconnected)`, a
//! [`ScanEvent::DriveDisconnected`] alert (drive and time) comes first, and the queue continues
//! with the next item (AC-11.1, AC-11.2). "Cancel this scan" ends the current item as
//! `Partial(Cancelled)` and moves on; "Cancel all" ends it the same way and drops the rest of
//! the queue (AC-1.5). The last event is always [`ScanEvent::Finished`].
//!
//! Quick scans (task B8) run through the same queue with the lighter walk of [`scan_item`]: the
//! result is flagged approximate, there is no item limit and no administrator prompt.

use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::SystemTime;

use super::contract::{
    CoreError, DriveKind, PartialReason, ResultState, ResultsSource, ScanControl, ScanEvent,
    ScanHandle, ScanRequest, ScanResult, ScanService,
};
use super::history::HistoryStore;
use super::modes::{self, Limits};
use super::paths::{check_start_path, PathPolicy};
use super::scan_full::{scan_item, ItemEnv, ItemParams};
use super::scope::ScopeRules;
use super::source::TreeSource;
use crate::platform::{self, DirReader, RawEntry};

type DriveProbe = dyn Fn(&Path) -> DriveKind + Send + Sync;

struct Config {
    reader: Arc<dyn DirReader>,
    extra_protected: Vec<PathBuf>,
    case_insensitive: bool,
    limits: Limits,
    drive_kind: Arc<DriveProbe>,
    /// Where complete full scans are saved as versions (AC-10.1). `None`: nothing is saved.
    history: Option<HistoryStore>,
}

/// Scans folders on the real file system. Cheap to clone.
#[derive(Clone)]
pub struct RealScanService {
    config: Arc<Config>,
}

/// The reader of the running platform, as a shareable value.
struct PlatformReader;

impl DirReader for PlatformReader {
    fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
        platform::reader().list_dir(path, out)
    }
    fn dir_identity(&self, path: &Path) -> Option<platform::FileIdentity> {
        platform::reader().dir_identity(path)
    }
    fn file_sizes(&self, path: &Path) -> Option<(u64, u64)> {
        platform::reader().file_sizes(path)
    }
    fn link_target(&self, path: &Path) -> Option<PathBuf> {
        platform::reader().link_target(path)
    }
    fn is_available(&self, path: &Path) -> bool {
        platform::reader().is_available(path)
    }
    fn set_background_priority(&self, on: bool) {
        platform::reader().set_background_priority(on);
    }
}

impl RealScanService {
    /// The service the app uses: the reader, protected folders and drive detection of this
    /// platform. The caller still fills `system_root` and `cloud_roots` in the request.
    pub fn for_platform() -> Self {
        let p = platform::current();
        Self::with_parts(
            Arc::new(PlatformReader),
            p.protected_folders(),
            p.paths_are_case_insensitive(),
            Limits::default(),
            Box::new(|path| platform::current().drive_kind(path)),
        )
        .with_history(HistoryStore::for_platform())
    }

    /// Saves every complete full scan of this service as a version in `store` (or nothing, for
    /// `None`). Quick and partial scans are never saved. A failed save does not affect the scan.
    pub fn with_history(self, store: Option<HistoryStore>) -> Self {
        let c = &*self.config;
        Self {
            config: Arc::new(Config {
                reader: Arc::clone(&c.reader),
                extra_protected: c.extra_protected.clone(),
                case_insensitive: c.case_insensitive,
                limits: c.limits,
                drive_kind: Arc::clone(&c.drive_kind),
                history: store,
            }),
        }
    }

    /// A service with its own reader, protected folders, limits and drive detection. Used by
    /// tests to point the rules at fake folders and to use small limits.
    pub fn with_parts(
        reader: Arc<dyn DirReader>,
        extra_protected: Vec<PathBuf>,
        case_insensitive: bool,
        limits: Limits,
        drive_kind: Box<DriveProbe>,
    ) -> Self {
        Self {
            config: Arc::new(Config {
                reader,
                extra_protected,
                case_insensitive,
                limits,
                drive_kind: Arc::from(drive_kind),
                history: None,
            }),
        }
    }
}

impl ScanService for RealScanService {
    fn start(&self, request: ScanRequest) -> Result<ScanHandle, CoreError> {
        if request.starts.is_empty() {
            return Err(CoreError::InvalidInput(
                "Add at least one folder or drive to scan.".into(),
            ));
        }
        let (tx, rx) = channel();
        let control = Arc::new(ScanControl::new());
        let config = Arc::clone(&self.config);
        let thread_control = Arc::clone(&control);
        std::thread::Builder::new()
            .name("folder-lookup-scan".into())
            .spawn(move || run_queue(&config, &request, &thread_control, &tx))
            .map_err(|e| CoreError::Io(format!("Could not start the scan: {e}")))?;
        Ok(ScanHandle {
            events: rx,
            control,
        })
    }
}

fn run_queue(
    config: &Config,
    request: &ScanRequest,
    control: &ScanControl,
    events: &Sender<ScanEvent>,
) {
    let total = request.starts.len();
    let options = &request.options;
    let policy = PathPolicy {
        system_root: options.system_root.clone(),
        protected: config.extra_protected.clone(),
        case_insensitive: config.case_insensitive,
    };
    // Memory of the results that are alive: what the caller still holds, plus every item of this
    // queue that has finished. The 4 GB cap counts all of it (I4).
    let mut held = options.held_bytes;
    for (index, start) in request.starts.iter().enumerate() {
        if control.all_cancelled() {
            break;
        }
        let checked = match check_start_path(start, &policy) {
            Ok(c) => c,
            Err(error) => {
                let _ = events.send(ScanEvent::ItemFailed { index, error });
                continue;
            }
        };
        let drive_kind = (config.drive_kind)(&checked.path);
        let _ = events.send(ScanEvent::ItemStarted {
            index,
            total,
            path: checked.path.clone(),
            drive_kind,
        });
        let cores = options
            .cpu_cores
            .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
            .unwrap_or(1);
        let params = ItemParams {
            reader: config.reader.as_ref(),
            scope: ScopeRules::for_start(
                &checked.path,
                &checked.resolved,
                options,
                &config.extra_protected,
                config.case_insensitive,
            ),
            plan: modes::plan(
                options.mode,
                options.kind,
                drive_kind,
                cores,
                &config.limits,
            ),
            limits: config.limits,
            kind: options.kind,
            mode: options.mode,
            whole_drive: checked.is_drive_root,
            held_bytes: held,
            index,
            total,
        };
        let env = ItemEnv {
            control,
            token: control.item_token(),
            events,
        };
        match scan_item(&checked.path, &params, &env) {
            Ok(outcome) => {
                if outcome.state == ResultState::Partial(PartialReason::Disconnected) {
                    let _ = events.send(ScanEvent::DriveDisconnected {
                        index,
                        drive: drive_root_of(&checked.path),
                        at: outcome.disconnected_at.unwrap_or_else(SystemTime::now),
                    });
                }
                let source = TreeSource::new(outcome.tree);
                let summary = source.summary();
                let tree = Arc::clone(source.tree());
                held = held.saturating_add(tree.projected_memory_bytes());
                let _ = events.send(ScanEvent::ItemFinished {
                    index,
                    result: ScanResult {
                        summary,
                        source: Arc::new(source),
                    },
                });
                // Only a complete full scan becomes a version (AC-10.1); `save` checks that.
                // The result is already with the UI, so the save does not delay it, and a failed
                // save (disk full, no app-data folder) never fails the scan.
                if let Some(history) = &config.history {
                    let _ = history.save(&tree);
                }
            }
            Err(error) => {
                let _ = events.send(ScanEvent::ItemFailed { index, error });
            }
        }
    }
    let _ = events.send(ScanEvent::Finished {
        cancelled_all: control.all_cancelled(),
    });
}

/// The top of the drive or share that holds `path` (`C:\`, `\\server\share\`, `/`).
pub fn drive_root_of(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c.as_os_str()),
            _ => break,
        }
    }
    if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{NodeKind, NodeStatus, ScanKind, ScanMode, ScanOptions};
    use std::fs;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::time::Duration;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "folder-lookup-q-{}-{}-{tag}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self, rel: &str, bytes: usize) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, vec![b'x'; bytes]).unwrap();
            p
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn service() -> RealScanService {
        RealScanService::with_parts(
            Arc::new(PlatformReader),
            Vec::new(),
            cfg!(windows),
            Limits::default(),
            Box::new(|_| DriveKind::Ssd),
        )
    }

    fn request(starts: Vec<PathBuf>) -> ScanRequest {
        ScanRequest {
            starts,
            options: ScanOptions::new(ScanKind::Full, ScanMode::Performance),
        }
    }

    fn collect(h: &ScanHandle) -> Vec<ScanEvent> {
        let mut out = Vec::new();
        while let Ok(e) = h.events.recv_timeout(Duration::from_secs(30)) {
            let last = matches!(e, ScanEvent::Finished { .. });
            out.push(e);
            if last {
                break;
            }
        }
        out
    }

    fn tag(e: &ScanEvent) -> String {
        match e {
            ScanEvent::ItemStarted { index, .. } => format!("start{index}"),
            ScanEvent::Progress(_) => "progress".into(),
            ScanEvent::Notice { .. } => "notice".into(),
            ScanEvent::DriveDisconnected { index, .. } => format!("disc{index}"),
            ScanEvent::ItemFinished { index, .. } => format!("done{index}"),
            ScanEvent::ItemFailed { index, .. } => format!("fail{index}"),
            ScanEvent::Finished { cancelled_all } => format!("end{cancelled_all}"),
        }
    }

    fn tags(ev: &[ScanEvent]) -> Vec<String> {
        ev.iter().map(tag).filter(|t| t != "progress").collect()
    }

    fn results(ev: &[ScanEvent]) -> Vec<ScanResult> {
        ev.iter()
            .filter_map(|e| match e {
                ScanEvent::ItemFinished { result, .. } => Some(result.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn start_points_run_one_after_another_and_a_bad_one_moves_on() {
        // AC-1.4, AC-1.3.
        let s = Scratch::new("order");
        s.file("a/one.bin", 1000);
        s.file("b/two.bin", 2000);
        let missing = s.0.join("missing");
        let h = service()
            .start(request(vec![s.0.join("a"), missing, s.0.join("b")]))
            .unwrap();
        let ev = collect(&h);
        assert_eq!(
            tags(&ev),
            ["start0", "done0", "fail1", "start2", "done2", "endfalse"]
        );
        let r = results(&ev);
        assert_eq!(r[0].summary.total_size, 1000);
        assert_eq!(r[1].summary.total_size, 2000);
        assert!(matches!(
            ev.iter().find_map(|e| match e {
                ScanEvent::ItemFailed { error, .. } => Some(error.clone()),
                _ => None,
            }),
            Some(CoreError::PathNotFound(_))
        ));
        // The result reads through the contract.
        let src = &r[0].source;
        assert_eq!(src.node(0).unwrap().size, 1000);
    }

    #[test]
    fn a_link_to_the_parent_of_the_system_folder_cannot_hide_protected_and_cloud_folders() {
        // B1 (reviewer scenario): `jump` is a junction/symlink to a fake system drive that
        // holds `Windows` and `OneDrive`. Scanning through `jump` must give the same result as
        // scanning the drive itself.
        use crate::core::testutil::{dir_link, LinkGuard};
        let s = Scratch::new("b1");
        s.file("disk/f.bin", 1000);
        s.file("disk/Windows/w.bin", 1000);
        s.file("disk/OneDrive/o.bin", 1000);
        let disk = s.0.join("disk");
        let jump = s.0.join("jump");
        if !dir_link(&jump, &disk) {
            return;
        }
        let _links = LinkGuard(vec![jump.clone()]);
        let mut req = request(vec![
            disk.clone(),
            jump.clone(),
            jump.join("Windows"),
            jump.join("OneDrive"),
        ]);
        req.options.system_root = Some(disk.join("Windows"));
        req.options.cloud_roots = vec![disk.join("OneDrive")];
        let ev = collect(&service().start(req).unwrap());
        assert_eq!(
            tags(&ev),
            ["start0", "done0", "start1", "done1", "fail2", "start3", "done3", "endfalse"]
        );
        let r = results(&ev);
        // Direct start and start through the link: 1000 bytes, two folders listed as skipped.
        for res in &r[..2] {
            assert_eq!(res.summary.total_size, 1000);
            assert_eq!(res.summary.skipped_count, 2);
            let status = |name: &str| {
                (0..10)
                    .filter_map(|i| res.source.node(i))
                    .find(|n| n.name == name)
                    .map(|n| n.status)
            };
            assert_eq!(status("Windows"), Some(NodeStatus::SkippedProtected));
            assert_eq!(status("OneDrive"), Some(NodeStatus::SkippedCloud));
        }
        // A start inside the link that really is the system folder is refused.
        assert!(matches!(
            ev.iter().find_map(|e| match e {
                ScanEvent::ItemFailed { error, .. } => Some(error.clone()),
                _ => None,
            }),
            Some(CoreError::SystemFolderRefused(_))
        ));
        // A start inside the cloud root (through the link) is the user's choice: it is read.
        assert_eq!(r[2].summary.total_size, 1000);
    }

    #[test]
    fn empty_queue_is_refused() {
        assert!(matches!(
            service().start(request(vec![])),
            Err(CoreError::InvalidInput(_))
        ));
    }

    fn quick_request(starts: Vec<PathBuf>) -> ScanRequest {
        let mut r = request(starts);
        r.options.kind = ScanKind::Quick;
        r
    }

    #[test]
    fn quick_scan_is_approximate_and_matches_the_full_scan_totals() {
        let s = Scratch::new("quick");
        s.file("a.txt", 10);
        s.file("sub/b.bin", 10_000);
        s.file("sub/deeper/c.bin", 1);
        fs::create_dir_all(s.0.join("empty")).unwrap();
        let before = fs::read(s.0.join("sub/b.bin")).unwrap();
        let quick = collect(&service().start(quick_request(vec![s.0.clone()])).unwrap());
        assert_eq!(tags(&quick), ["start0", "done0", "endfalse"]);
        let q = &results(&quick)[0].summary;
        assert!(q.approximate);
        assert_eq!(q.scan_kind, ScanKind::Quick);
        assert_eq!(q.state, ResultState::Complete);
        let full = collect(&service().start(request(vec![s.0.clone()])).unwrap());
        let f = &results(&full)[0].summary;
        assert!(!f.approximate);
        assert_eq!(q.total_size, f.total_size);
        assert_eq!(q.total_size, 10_011);
        assert_eq!((q.file_count, q.folder_count), (3, 4));
        // No allocated-size reading: a quick scan reports the logical size.
        assert_eq!(q.total_allocated, q.total_size);
        assert_eq!(fs::read(s.0.join("sub/b.bin")).unwrap(), before);
    }

    #[test]
    fn quick_scan_has_no_item_limit_and_no_notice() {
        let s = Scratch::new("quicklimit");
        for i in 0..40 {
            s.file(&format!("d{}/f{i}.bin", i % 4), 5);
        }
        let limits = Limits {
            item_limit: 10,
            notice_items: 5,
            ..Limits::default()
        };
        let svc = RealScanService::with_parts(
            Arc::new(PlatformReader),
            Vec::new(),
            cfg!(windows),
            limits,
            Box::new(|_| DriveKind::Ssd),
        );
        let mut r = quick_request(vec![s.0.clone()]);
        r.options.mode = ScanMode::Normal;
        let ev = collect(&svc.start(r).unwrap());
        assert!(!ev.iter().any(|e| matches!(e, ScanEvent::Notice { .. })));
        let sum = &results(&ev)[0].summary;
        assert_eq!(sum.state, ResultState::Complete);
        assert_eq!(sum.file_count, 40);
        // The same tree as a full scan in normal mode stops at the limit.
        let mut f = request(vec![s.0.clone()]);
        f.options.mode = ScanMode::Normal;
        let ev = collect(&svc.start(f).unwrap());
        assert_eq!(
            results(&ev)[0].summary.state,
            ResultState::Partial(PartialReason::NormalModeLimit)
        );
    }

    #[test]
    fn quick_scan_does_not_re_read_hard_links_and_keeps_the_scope_rules() {
        let s = Scratch::new("quickscope");
        let orig = s.file("original.dat", 1_000);
        let linked = fs::hard_link(&orig, s.0.join("linked.dat")).is_ok();
        s.file("keep/k.bin", 7);
        s.file("skipme/x.bin", 99);
        let svc = RealScanService::with_parts(
            Arc::new(PlatformReader),
            vec![s.0.join("skipme")],
            cfg!(windows),
            Limits::default(),
            Box::new(|_| DriveKind::Ssd),
        );
        let ev = collect(&svc.start(quick_request(vec![s.0.clone()])).unwrap());
        let r = &results(&ev)[0];
        let expect = if linked { 2_007 } else { 1_007 };
        // A file with two names is counted under each name: that is one of the approximations.
        assert_eq!(r.summary.total_size, expect);
        assert_eq!(r.summary.skipped_count, 1);
        let skipped = (0..10)
            .filter_map(|i| r.source.node(i))
            .find(|n| n.name == "skipme")
            .unwrap();
        assert_eq!(skipped.status, NodeStatus::SkippedProtected);
        assert_eq!(skipped.size, 0);
    }

    #[test]
    fn quick_scan_cancel_and_queue_work_like_a_full_scan() {
        let a = Scratch::new("qa");
        a.file("f.bin", 3);
        let b = Scratch::new("qb");
        b.file("g.bin", 4);
        let missing = a.0.join("not-there");
        let h = service()
            .start(quick_request(vec![a.0.clone(), missing, b.0.clone()]))
            .unwrap();
        let ev = collect(&h);
        assert_eq!(
            tags(&ev),
            ["start0", "done0", "fail1", "start2", "done2", "endfalse"]
        );
        assert!(results(&ev).iter().all(|r| r.summary.approximate));
        // Cancel all before the first item ends the queue at once.
        let h = service()
            .start(quick_request(vec![a.0.clone(), b.0.clone()]))
            .unwrap();
        h.cancel_all();
        let ev = collect(&h);
        assert!(matches!(
            ev.last(),
            Some(ScanEvent::Finished {
                cancelled_all: true
            })
        ));
        assert!(results(&ev).len() <= 1);
    }

    #[test]
    fn only_complete_full_scans_become_versions() {
        use crate::core::contract::{HistoryService, KEPT_VERSIONS};
        let s = Scratch::new("hist");
        s.file("a.txt", 10);
        s.file("sub/b.bin", 20);
        let store = HistoryStore::new(PathBuf::from(format!("{}-hist", s.0.display())), true);
        let hist_dir = store.dir().to_path_buf();
        let svc = service().with_history(Some(store.clone()));
        let versions = || store.versions(&s.0).unwrap();
        // A quick scan is not saved.
        let ev = collect(&svc.start(quick_request(vec![s.0.clone()])).unwrap());
        assert_eq!(results(&ev).len(), 1);
        assert!(versions().is_empty());
        // A cancelled scan is not saved.
        let h = svc.start(request(vec![s.0.clone()])).unwrap();
        h.cancel_all();
        let _ = collect(&h);
        assert!(versions().is_empty());
        // Complete full scans are, and the fourth replaces the oldest.
        for n in 1..=4u64 {
            let ev = collect(&svc.start(request(vec![s.0.clone()])).unwrap());
            assert_eq!(results(&ev)[0].summary.total_size, 30);
            let v = versions();
            assert_eq!(v.len(), (n as usize).min(KEPT_VERSIONS));
            assert_eq!(v[0].id, n);
            assert_eq!(v[0].total_size, 30);
        }
        // A service without a store saves nothing and still scans.
        let none = service();
        let _ = collect(&none.start(request(vec![s.0.clone()])).unwrap());
        assert_eq!(versions().len(), 3);
        let _ = fs::remove_dir_all(hist_dir);
    }

    #[test]
    fn the_system_root_is_refused_as_a_start_point() {
        // AC-5.4.
        let s = Scratch::new("sys");
        s.file("Windows/x.dll", 10);
        let mut r = request(vec![s.0.join("windows")]);
        r.options.system_root = Some(s.0.join("Windows"));
        let ev = collect(&service().start(r).unwrap());
        assert_eq!(tags(&ev), ["fail0", "endfalse"]);
    }

    /// Reads normally until it has listed `after` folders, then the "drive" is gone.
    struct Unplugging {
        inner: PlatformReader,
        listed: AtomicUsize,
        after: usize,
        prefix: PathBuf,
    }
    impl Unplugging {
        fn gone(&self) -> bool {
            self.listed.load(Ordering::SeqCst) > self.after
        }
        fn mine(&self, p: &Path) -> bool {
            p.starts_with(&self.prefix)
        }
    }
    impl DirReader for Unplugging {
        fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
            if self.mine(path) {
                self.listed.fetch_add(1, Ordering::SeqCst);
                if self.gone() {
                    return Err(std::io::Error::other("device not ready"));
                }
            }
            self.inner.list_dir(path, out)
        }
        fn dir_identity(&self, p: &Path) -> Option<platform::FileIdentity> {
            self.inner.dir_identity(p)
        }
        fn file_sizes(&self, p: &Path) -> Option<(u64, u64)> {
            self.inner.file_sizes(p)
        }
        fn link_target(&self, p: &Path) -> Option<PathBuf> {
            self.inner.link_target(p)
        }
        fn is_available(&self, p: &Path) -> bool {
            // The drive root goes with the folder: the whole drive is unplugged.
            !((self.mine(p) || self.prefix.starts_with(p)) && self.gone())
        }
    }

    #[test]
    fn a_disconnected_drive_is_partial_alerts_and_the_queue_continues() {
        // AC-11.1, AC-11.2.
        let s = Scratch::new("disc");
        for i in 0..6 {
            s.file(&format!("a/d{i}/f.bin"), 100);
        }
        s.file("b/ok.bin", 500);
        let reader = Unplugging {
            inner: PlatformReader,
            listed: AtomicUsize::new(0),
            after: 2,
            prefix: s.0.join("a"),
        };
        let svc = RealScanService::with_parts(
            Arc::new(reader),
            Vec::new(),
            cfg!(windows),
            Limits::default(),
            Box::new(|_| DriveKind::Ssd),
        );
        let ev = collect(
            &svc.start(request(vec![s.0.join("a"), s.0.join("b")]))
                .unwrap(),
        );
        assert_eq!(
            tags(&ev),
            ["start0", "disc0", "done0", "start1", "done1", "endfalse"]
        );
        let r = results(&ev);
        assert_eq!(
            r[0].summary.state,
            ResultState::Partial(PartialReason::Disconnected)
        );
        assert_eq!(r[1].summary.state, ResultState::Complete);
        assert_eq!(r[1].summary.total_size, 500);
        let alert = ev.iter().find_map(|e| match e {
            ScanEvent::DriveDisconnected { drive, at, .. } => Some((drive.clone(), *at)),
            _ => None,
        });
        let (drive, _at) = alert.unwrap();
        assert_eq!(drive, drive_root_of(&s.0.join("a")));
    }

    #[test]
    fn cancel_all_stops_the_item_and_drops_the_rest() {
        // AC-1.5.
        let s = Scratch::new("all");
        s.file("a/x.bin", 10);
        s.file("b/y.bin", 10);
        let svc = service();
        let h = svc
            .start(request(vec![s.0.join("a"), s.0.join("b")]))
            .unwrap();
        h.cancel_all();
        let ev = collect(&h);
        assert_eq!(ev.last().map(tag).as_deref(), Some("endtrue"));
        assert!(!tags(&ev).contains(&"start1".to_string()));
    }

    #[test]
    fn cancel_this_moves_to_the_next_item() {
        // Cancel before the first item starts its token is not affected, so cancel from a
        // reader that triggers the cancel while item 0 runs.
        struct CancelOnList {
            control: std::sync::Mutex<Option<Arc<ScanControl>>>,
            prefix: PathBuf,
        }
        impl DirReader for CancelOnList {
            fn list_dir(&self, path: &Path, out: &mut Vec<RawEntry>) -> std::io::Result<()> {
                if path.starts_with(&self.prefix) && path != self.prefix {
                    if let Some(c) = self.control.lock().unwrap().as_ref() {
                        c.cancel_this();
                    }
                }
                PlatformReader.list_dir(path, out)
            }
            fn dir_identity(&self, p: &Path) -> Option<platform::FileIdentity> {
                PlatformReader.dir_identity(p)
            }
            fn file_sizes(&self, p: &Path) -> Option<(u64, u64)> {
                PlatformReader.file_sizes(p)
            }
            fn link_target(&self, p: &Path) -> Option<PathBuf> {
                PlatformReader.link_target(p)
            }
        }
        let s = Scratch::new("this");
        s.file("a/sub/x.bin", 10);
        s.file("b/y.bin", 20);
        let reader = Arc::new(CancelOnList {
            control: std::sync::Mutex::new(None),
            prefix: s.0.join("a"),
        });
        let svc = RealScanService::with_parts(
            reader.clone(),
            Vec::new(),
            cfg!(windows),
            Limits::default(),
            Box::new(|_| DriveKind::Ssd),
        );
        let h = svc
            .start(request(vec![s.0.join("a"), s.0.join("b")]))
            .unwrap();
        *reader.control.lock().unwrap() = Some(h.control.clone());
        let ev = collect(&h);
        let r = results(&ev);
        assert_eq!(r.len(), 2);
        assert_eq!(
            r[0].summary.state,
            ResultState::Partial(PartialReason::Cancelled)
        );
        assert_eq!(r[1].summary.state, ResultState::Complete);
        assert_eq!(ev.last().map(tag).as_deref(), Some("endfalse"));
    }

    #[test]
    fn real_files_match_the_known_sizes_and_the_scan_changes_nothing() {
        let s = Scratch::new("real");
        s.file("a.txt", 10);
        s.file("sub/b.bin", 10_000);
        s.file("sub/deeper/c.bin", 1);
        fs::create_dir_all(s.0.join("empty")).unwrap();
        let before = fs::read(s.0.join("sub/b.bin")).unwrap();
        let ev = collect(&service().start(request(vec![s.0.clone()])).unwrap());
        let r = &results(&ev)[0];
        assert_eq!(r.summary.total_size, 10_011);
        assert_eq!(r.summary.file_count, 3);
        assert_eq!(r.summary.folder_count, 4);
        assert!(r.summary.total_allocated >= r.summary.total_size);
        assert_eq!(fs::read(s.0.join("sub/b.bin")).unwrap(), before);
    }

    #[test]
    fn real_hard_link_counts_once_with_the_current_size() {
        // AC-3.2 on the real file system (NTFS, ext4, APFS all support hard links).
        let s = Scratch::new("hl");
        let orig = s.file("original.dat", 16_384);
        let link = s.0.join("linked.dat");
        if fs::hard_link(&orig, &link).is_err() {
            return; // file system without hard links
        }
        // Grow the file through the second name.
        let mut f = fs::OpenOptions::new().append(true).open(&link).unwrap();
        f.write_all(&[1u8; 5000]).unwrap();
        drop(f);
        let ev = collect(&service().start(request(vec![s.0.clone()])).unwrap());
        let r = &results(&ev)[0];
        assert_eq!(r.summary.total_size, 21_384, "one file, current size");
    }

    #[test]
    fn real_loop_is_listed_as_a_link_and_not_followed() {
        // AC-5.6: a junction (Windows) or symlink (Unix) back to the parent.
        let s = Scratch::new("loop");
        s.file("loop/a/f.bin", 100);
        let back = s.0.join("loop/a/back");
        let made = make_dir_link(&s.0.join("loop"), &back);
        if !made {
            return; // not allowed on this machine
        }
        let ev = collect(&service().start(request(vec![s.0.clone()])).unwrap());
        let r = &results(&ev)[0];
        assert_eq!(r.summary.total_size, 100);
        let t = &r.source;
        let id = (0..r.summary.file_count as u32 + 10)
            .find(|&i| t.node(i).is_some_and(|n| n.name == "back"))
            .expect("back is listed");
        let n = t.node(id).unwrap();
        assert_eq!(n.kind, NodeKind::Link);
        assert_eq!(n.status, NodeStatus::Normal);
        assert!(n.link_target.is_some());
    }

    #[cfg(windows)]
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(unix)]
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    /// Compares a scan of a tree made by `scripts\make-test-tree.ps1` with its `expected.json`.
    /// Run by hand: `FL_TEST_TREE=D:\fl-bench\b5 cargo test real_tree -- --nocapture`.
    #[test]
    fn real_tree_matches_expected_json() {
        let Some(root) = std::env::var_os("FL_TEST_TREE").map(PathBuf::from) else {
            return;
        };
        let json = fs::read_to_string(root.join("expected.json")).unwrap();
        let num = |section: &str, key: &str| -> u64 {
            let at = json.find(&format!("\"{section}\"")).unwrap();
            let rest = &json[at..];
            let k = rest.find(&format!("\"{key}\"")).unwrap();
            rest[k..]
                .split(':')
                .nth(1)
                .unwrap()
                .trim()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        let ev = collect(&service().start(request(vec![root.clone()])).unwrap());
        let r = &results(&ev)[0];
        let s = &r.summary;
        println!(
            "scanned: {} files, {} folders, {} bytes, {} allocated, {:?}",
            s.file_count, s.folder_count, s.total_size, s.total_allocated, s.elapsed
        );
        // The scan also finds expected.json itself, and the denied folder only when it is not
        // denied. Pick the section that fits and require an exact match.
        let own = fs::metadata(root.join("expected.json")).unwrap().len();
        let cluster = num("clusterSize", "clusterSize").max(1);
        let own_alloc = own.div_ceil(cluster) * cluster;
        let section = ["scanWhenNoAccessDenied", "counts"]
            .into_iter()
            .find(|sec| s.total_size == num(sec, "bytes") + own)
            .expect("logical total matches expected.json to the byte");
        assert_eq!(
            s.total_allocated,
            num(section, "allocatedBytesEstimate") + own_alloc
        );
        assert_eq!(s.folder_count, num(section, "folders") + 1, "plus the root");
        // Two names of one hard link are two files; the script does not count the extra name.
        let extra = num("counts", "extraHardLinkNames");
        assert_eq!(
            s.file_count,
            num(section, "files") + extra + 1,
            "plus the extra hard link name and expected.json"
        );
        println!("exact match with section {section}");
    }

    #[test]
    fn portable_std_walker_gives_the_same_totals_as_the_platform_reader() {
        // The fallback for macOS and Linux (also runnable here) against the native reader.
        let s = Scratch::new("std");
        for i in 0..20 {
            s.file(&format!("d{}/e{}/f{i}.bin", i % 4, i % 3), 100 * i + 1);
        }
        let std_svc = RealScanService::with_parts(
            Arc::new(platform::StdReader),
            Vec::new(),
            cfg!(windows),
            Limits::default(),
            Box::new(|_| DriveKind::Hdd),
        );
        let a = &results(&collect(
            &std_svc.start(request(vec![s.0.clone()])).unwrap(),
        ))[0]
            .summary
            .clone();
        let b = &results(&collect(
            &service().start(request(vec![s.0.clone()])).unwrap(),
        ))[0]
            .summary
            .clone();
        assert_eq!(
            (a.total_size, a.file_count, a.folder_count),
            (b.total_size, b.file_count, b.folder_count)
        );
        assert_eq!(a.file_count, 20);
    }

    /// Timing by hand: `FL_SPEED_PATH=D:\ cargo test --release speed_of_real_scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn speed_of_real_scan() {
        let Some(path) = std::env::var_os("FL_SPEED_PATH").map(PathBuf::from) else {
            return;
        };
        for (kind, mode) in [
            (ScanKind::Full, ScanMode::Performance),
            (ScanKind::Quick, ScanMode::Performance),
            (ScanKind::Full, ScanMode::Normal),
            (ScanKind::Quick, ScanMode::Normal),
        ] {
            let mut r = request(vec![path.clone()]);
            r.options.mode = mode;
            r.options.kind = kind;
            r.options.system_root = platform::current().system_root();
            // History goes to a scratch folder, never into the user's real app-data folder.
            let scratch =
                std::env::temp_dir().join(format!("fl-speed-hist-{}", std::process::id()));
            let svc = RealScanService::for_platform()
                .with_history(Some(HistoryStore::new(scratch.clone(), cfg!(windows))));
            let began = std::time::Instant::now();
            let ev = collect(&svc.start(r).unwrap());
            let el = began.elapsed();
            let _ = fs::remove_dir_all(&scratch);
            let res = &results(&ev)[0];
            let s = &res.summary;
            println!(
                "{kind:?} {mode:?}: {:?} files {} folders {} bytes {} state {:?} -> {:.0} files/s, mem {} MB",
                el,
                s.file_count,
                s.folder_count,
                s.total_size,
                s.state,
                s.file_count as f64 / el.as_secs_f64(),
                res.source.memory_bytes() / 1_000_000
            );
        }
    }

    /// Size and speed of saved versions by hand:
    /// `FL_SPEED_PATH=D:\ cargo test --release history_of_real_scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn history_of_real_scan() {
        use crate::core::contract::{CompareRequest, HistoryService};
        let Some(path) = std::env::var_os("FL_SPEED_PATH").map(PathBuf::from) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("fl-hist-{}", std::process::id()));
        let store = HistoryStore::new(dir.clone(), cfg!(windows));
        let mut r = request(vec![path.clone()]);
        r.options.system_root = platform::current().system_root();
        let plain = RealScanService::for_platform().with_history(None);
        let saving = RealScanService::for_platform().with_history(Some(store.clone()));
        let time = |svc: &RealScanService| {
            let began = std::time::Instant::now();
            let ev = collect(&svc.start(r.clone()).unwrap());
            (began.elapsed(), results(&ev)[0].summary.clone())
        };
        let (without, s) = time(&plain);
        println!("scan without saving: {without:?}, {} files", s.file_count);
        for n in 1..=2 {
            let (with, _) = time(&saving);
            println!("scan {n} with saving: {with:?}");
        }
        let bytes: u64 = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        println!("two versions on disk: {} MB", bytes / 1_000_000);
        let began = std::time::Instant::now();
        let c = store
            .compare(&CompareRequest {
                path,
                older: 1,
                newer: 2,
            })
            .unwrap();
        println!("compare: {:?}, {} rows", began.elapsed(), c.rows.len());
        let _ = fs::remove_dir_all(dir);
    }
}
