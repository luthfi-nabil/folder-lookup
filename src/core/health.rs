//! Disk health (F14, task H3): the verdict rules and the reading service.
//!
//! Platform-neutral. The device requests are behind [`HealthProbe`]; this file decides which
//! drives are asked, asks each physical disk once, applies the 5-second limit and turns the
//! readings into a verdict. The same readings always give the same verdict (AC-14.4).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::contract::{
    AssessedDisk, Assessment, DiskBus, DiskHealth, DriveHealth, DriveInfo, DriveKind, HealthEvent,
    HealthService, Reading, Unavailable, Verdict, VerdictReason, HEALTH_TIMEOUT,
};
use super::paths::is_inside;
use crate::platform::{self, HealthProbe};

/// Wear at or above this many percent is "Caution". A project choice, not a standard.
pub const WEAR_CAUTION_PERCENT: u32 = 90;

/// Largest sector count taken as a count (`plan\specs.md`, "Sector count limit").
pub const SECTOR_COUNT_MAX: u64 = 65_535;

/// The reading of SATA attribute 5, 197 or 198 from its 48-bit raw value, `None` when the
/// attribute is not in the table. A value above the limit is never cut to its low bits.
pub fn sector_count(raw: Option<u64>) -> Reading<u64> {
    match raw {
        None => Reading::Missing(Unavailable::NotReported),
        Some(n) if n > SECTOR_COUNT_MAX => Reading::Missing(Unavailable::UnclearSectorCount),
        Some(n) => Reading::Known(n),
    }
}

fn has_unclear_count(h: &DiskHealth) -> bool {
    [h.reallocated, h.pending, h.uncorrectable]
        .contains(&Reading::Missing(Unavailable::UnclearSectorCount))
}

/// Volume label Google Drive gives its virtual drive letter.
const CLOUD_LABEL: &str = "Google Drive";

/// The verdict of one disk (`plan\specs.md`, "Verdict rules"): first matching rule wins, and
/// the reasons name every rule that matched.
pub fn assess(h: &DiskHealth) -> Assessment {
    use VerdictReason as R;
    let flags = h.nvme_warning.unwrap_or(0);
    let bit = |n: u8| flags & (1 << n) != 0;

    let mut failing = Vec::new();
    if h.failure_predicted == Some(true) {
        failing.push(R::FailurePredicted);
    }
    for (n, reason) in [
        (0, R::SpareLow),
        (2, R::ReliabilityReduced),
        (3, R::ReadOnlyMedia),
        (4, R::BackupMemoryFailed),
        (5, R::PersistentMemoryUnreliable),
    ] {
        if bit(n) {
            failing.push(reason);
        }
    }

    let mut caution = Vec::new();
    if bit(1) {
        caution.push(R::TemperatureWarning);
    }
    if let Some(w) = h.wear_percent.known() {
        if w >= WEAR_CAUTION_PERCENT {
            caution.push(R::WearHigh(w));
        }
    }
    type Count = fn(u64) -> VerdictReason;
    for (value, reason) in [
        (h.media_errors, R::MediaErrors as Count),
        (h.reallocated, R::Reallocated as Count),
        (h.pending, R::Pending as Count),
        (h.uncorrectable, R::Uncorrectable as Count),
    ] {
        if let Some(n) = value.known().filter(|n| *n > 0) {
            caution.push(reason(n));
        }
    }

    let unclear = has_unclear_count(h);
    let verdict = if !failing.is_empty() {
        Verdict::Failing
    } else if !caution.is_empty() {
        Verdict::Caution
    } else if h.has_report() && !unclear {
        Verdict::Good
    } else {
        Verdict::NotAvailable
    };
    let mut reasons = failing;
    reasons.append(&mut caution);
    if reasons.is_empty() {
        reasons.push(match verdict {
            Verdict::Good if h.has_unknown_warning_flag() => R::UnknownWarningFlag,
            Verdict::Good => R::NoWarnings,
            _ if unclear => R::NoReport(Unavailable::UnclearSectorCount),
            _ => R::NoReport(h.unavailable.unwrap_or(Unavailable::NotReported)),
        });
    }
    Assessment { verdict, reasons }
}

/// The card of one drive from its disks (AC-14.10): the worst verdict wins, and "Good" only
/// when every disk said "Good".
pub fn combine(root: PathBuf, disks: Vec<DiskHealth>) -> DriveHealth {
    let disks: Vec<AssessedDisk> = disks
        .into_iter()
        .map(|health| AssessedDisk {
            assessment: assess(&health),
            health,
        })
        .collect();
    let has = |v: Verdict| disks.iter().any(|d| d.assessment.verdict == v);
    let verdict = if has(Verdict::Failing) {
        Verdict::Failing
    } else if has(Verdict::Caution) {
        Verdict::Caution
    } else if has(Verdict::NotAvailable) || disks.is_empty() {
        Verdict::NotAvailable
    } else {
        Verdict::Good
    };
    let incomplete = disks.len() > 1 && has(Verdict::NotAvailable);
    let unavailable = disks.is_empty().then_some(Unavailable::NotSupported);
    DriveHealth {
        root,
        disks,
        verdict,
        incomplete,
        unavailable,
    }
}

/// The card of a drive that could not be asked at all.
pub fn not_queried(root: PathBuf, why: Unavailable) -> DriveHealth {
    DriveHealth {
        root,
        disks: Vec::new(),
        verdict: Verdict::NotAvailable,
        incomplete: false,
        unavailable: Some(why),
    }
}

/// Whether a disk without a report may report more to an administrator (`plan\specs.md`,
/// "When a drive says needs administrator"): SATA, USB or access refused. Disks that timed
/// out, vanished, are virtual or on the network never qualify.
pub fn may_report_more(h: &DiskHealth) -> bool {
    if h.has_report() {
        return false;
    }
    match h.unavailable {
        Some(Unavailable::AccessRefused) => true,
        Some(
            Unavailable::NoAnswer
            | Unavailable::Removed
            | Unavailable::VirtualDisk
            | Unavailable::NetworkOrCloud
            | Unavailable::NotSupportedOnSystem
            | Unavailable::Asleep
            | Unavailable::UnclearSectorCount,
        ) => false,
        _ => matches!(h.bus, DiskBus::Sata | DiskBus::Usb),
    }
}

/// Whether the "Run as administrator" button is offered (AC-14.14).
pub fn offer_run_as_administrator(
    can_elevate: bool,
    elevated: bool,
    drives: &[DriveHealth],
) -> bool {
    can_elevate && !elevated && drives.iter().any(DriveHealth::needs_administrator)
}

/// True when any value of the disk was read.
fn has_values(h: &DiskHealth) -> bool {
    h.temperature_c.known().is_some()
        || h.power_on_hours.known().is_some()
        || h.reallocated.known().is_some()
        || h.pending.known().is_some()
        || h.uncorrectable.known().is_some()
}

/// One disk, normal route first. Only a disk that would say "needs administrator" goes to the
/// elevated route, and only when the app is elevated (AC-14.17, AC-14.18).
fn read_one(probe: &dyn HealthProbe, elevated: bool, disk: u32) -> DiskHealth {
    let mut health = probe.read_disk(disk);
    if !may_report_more(&health) {
        return health;
    }
    if !elevated {
        health.unavailable = Some(Unavailable::NeedsAdministrator);
        return health;
    }
    let mut health = probe.read_disk_elevated(health);
    if !health.has_report() {
        // Never ask for administrator rights again.
        health.unavailable = Some(if has_unclear_count(&health) {
            Unavailable::UnclearSectorCount
        } else if has_values(&health) {
            Unavailable::NotReported
        } else {
            Unavailable::NotSupported
        });
    }
    health
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The answer of one disk, shared by every drive letter on it.
struct Cell {
    slot: Mutex<Option<DiskHealth>>,
    ready: Condvar,
}

impl Cell {
    /// First answer wins: a late answer after the time limit is dropped.
    fn put(&self, health: DiskHealth) {
        let mut slot = lock(&self.slot);
        if slot.is_none() {
            *slot = Some(health);
            self.ready.notify_all();
        }
    }

    fn wait(&self, disk: u32, deadline: Instant) -> DiskHealth {
        let slot = lock(&self.slot);
        let left = deadline.saturating_duration_since(Instant::now());
        let (mut slot, _) = self
            .ready
            .wait_timeout_while(slot, left, |s| s.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        let health = slot
            .get_or_insert_with(|| {
                DiskHealth::nothing(disk, DiskBus::Unknown, Unavailable::NoAnswer)
            })
            .clone();
        self.ready.notify_all();
        health
    }
}

/// Requests that have not come back yet. They are not repeated while they are pending.
#[derive(Default)]
struct Pending {
    disks: HashSet<u32>,
    roots: HashSet<PathBuf>,
}

struct Shared {
    probe: Arc<dyn HealthProbe>,
    elevated: bool,
    cloud_roots: Vec<PathBuf>,
    case_insensitive: bool,
    pending: Mutex<Pending>,
}

/// State of one `read` call.
struct Run {
    shared: Arc<Shared>,
    cells: Mutex<HashMap<u32, Arc<Cell>>>,
    deadline: Instant,
}

impl Run {
    fn cell(self: &Arc<Self>, disk: u32) -> Arc<Cell> {
        let mut cells = lock(&self.cells);
        if let Some(c) = cells.get(&disk) {
            return c.clone();
        }
        let cell = Arc::new(Cell {
            slot: Mutex::new(None),
            ready: Condvar::new(),
        });
        cells.insert(disk, cell.clone());
        if lock(&self.shared.pending).disks.insert(disk) {
            let shared = self.shared.clone();
            let answer = cell.clone();
            std::thread::spawn(move || {
                let health = read_one(shared.probe.as_ref(), shared.elevated, disk);
                lock(&shared.pending).disks.remove(&disk);
                answer.put(health);
            });
        } else {
            cell.put(DiskHealth::nothing(
                disk,
                DiskBus::Unknown,
                Unavailable::NoAnswer,
            ));
        }
        cell
    }

    /// The physical disks of a drive, with the time limit.
    fn disks_of(self: &Arc<Self>, drive: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
        if !lock(&self.shared.pending).roots.insert(drive.root.clone()) {
            return Err(Unavailable::NoAnswer);
        }
        let (tx, rx) = channel();
        let shared = self.shared.clone();
        let asked = drive.clone();
        std::thread::spawn(move || {
            let disks = shared.probe.disks_of(&asked);
            lock(&shared.pending).roots.remove(&asked.root);
            let _ = tx.send(disks);
        });
        match rx.recv_timeout(self.deadline.saturating_duration_since(Instant::now())) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                Err(Unavailable::NoAnswer)
            }
        }
    }

    fn drive(self: &Arc<Self>, drive: &DriveInfo) -> DriveHealth {
        let shared = &self.shared;
        let cloud = drive.label.as_deref() == Some(CLOUD_LABEL)
            || shared
                .cloud_roots
                .iter()
                .any(|c| is_inside(&drive.root, c, shared.case_insensitive));
        if drive.kind == DriveKind::Network || cloud {
            return not_queried(drive.root.clone(), Unavailable::NetworkOrCloud);
        }
        let mut disks = match self.disks_of(drive) {
            Ok(d) => d,
            Err(why) => return not_queried(drive.root.clone(), why),
        };
        disks.sort_unstable();
        disks.dedup();
        // Start every disk before waiting for any of them.
        let cells: Vec<_> = disks.iter().map(|d| (*d, self.cell(*d))).collect();
        let healths = cells
            .into_iter()
            .map(|(disk, cell)| {
                let mut h = cell.wait(disk, self.deadline);
                // A spinning disk has no wear (AC-14.3).
                if drive.kind == DriveKind::Hdd && h.bus != DiskBus::Nvme {
                    h.wear_percent = Reading::DoesNotApply;
                }
                h
            })
            .collect();
        combine(drive.root.clone(), healths)
    }
}

/// The real [`HealthService`]. Keep one for the life of the app: it remembers which requests
/// are still unanswered.
pub struct HealthReader {
    shared: Arc<Shared>,
    timeout: Duration,
}

impl HealthReader {
    /// For tests and for [`health_service`].
    pub fn new(
        probe: Arc<dyn HealthProbe>,
        elevated: bool,
        cloud_roots: Vec<PathBuf>,
        timeout: Duration,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                probe,
                elevated,
                cloud_roots,
                case_insensitive: platform::current().paths_are_case_insensitive(),
                pending: Mutex::new(Pending::default()),
            }),
            timeout,
        }
    }
}

impl HealthService for HealthReader {
    fn read(&self, drives: Vec<DriveInfo>) -> Receiver<HealthEvent> {
        let (tx, rx) = channel();
        let run = Arc::new(Run {
            shared: self.shared.clone(),
            cells: Mutex::new(HashMap::new()),
            deadline: Instant::now() + self.timeout,
        });
        std::thread::spawn(move || {
            std::thread::scope(|s| {
                for drive in &drives {
                    let (run, tx) = (&run, tx.clone());
                    s.spawn(move || {
                        // The receiver may be gone when the window closed.
                        let _ = tx.send(HealthEvent::Drive(run.drive(drive)));
                    });
                }
            });
            let _ = tx.send(HealthEvent::Finished);
        });
        rx
    }
}

/// The health service of this system.
pub fn health_service() -> HealthReader {
    let p = platform::current();
    HealthReader::new(
        platform::health_probe(),
        p.is_elevated(),
        p.cloud_roots(),
        HEALTH_TIMEOUT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::SmartStatus;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::Sender;

    /// Only guards a test against hanging. No check depends on how fast the PC is.
    const HANG: Duration = Duration::from_secs(60);

    fn blank(disk: u32, bus: DiskBus) -> DiskHealth {
        DiskHealth::nothing(disk, bus, Unavailable::NotSupported)
    }

    fn good(disk: u32) -> DiskHealth {
        let mut h = blank(disk, DiskBus::Nvme);
        h.nvme_warning = Some(0);
        h.unavailable = None;
        h
    }

    #[test]
    fn good_needs_a_report_and_a_temperature_alone_is_not_enough() {
        assert_eq!(assess(&good(0)).verdict, Verdict::Good);
        let mut h = blank(0, DiskBus::Sata);
        h.temperature_c = Reading::Known(30);
        let a = assess(&h);
        assert_eq!(a.verdict, Verdict::NotAvailable);
        assert_eq!(
            a.reasons,
            [VerdictReason::NoReport(Unavailable::NotSupported)]
        );
        let mut p = blank(0, DiskBus::Sata);
        p.failure_predicted = Some(false);
        assert_eq!(assess(&p).verdict, Verdict::Good);
    }

    #[test]
    fn every_failing_and_caution_rule() {
        for bit in [0u8, 2, 3, 4, 5] {
            let mut h = good(0);
            h.nvme_warning = Some(1 << bit);
            assert_eq!(assess(&h).verdict, Verdict::Failing, "bit {bit}");
        }
        for bit in [1u8, 6, 7] {
            let mut h = good(0);
            h.nvme_warning = Some(1 << bit);
            let want = if bit == 1 {
                Verdict::Caution
            } else {
                Verdict::Good
            };
            assert_eq!(assess(&h).verdict, want, "bit {bit}");
        }
        let mut h = good(0);
        h.wear_percent = Reading::Known(89);
        assert_eq!(assess(&h).verdict, Verdict::Good);
        h.wear_percent = Reading::Known(90);
        assert_eq!(assess(&h).verdict, Verdict::Caution);
        let mutations: [fn(&mut DiskHealth); 4] = [
            |h| h.media_errors = Reading::Known(1),
            |h| h.reallocated = Reading::Known(1),
            |h| h.pending = Reading::Known(1),
            |h| h.uncorrectable = Reading::Known(1),
        ];
        for set in mutations {
            let mut h = good(0);
            set(&mut h);
            assert_eq!(assess(&h).verdict, Verdict::Caution);
            // Attribute values alone can warn without a report.
            let mut h = blank(0, DiskBus::Sata);
            set(&mut h);
            assert_eq!(assess(&h).verdict, Verdict::Caution);
        }
    }

    #[test]
    fn first_rule_wins_and_all_matches_are_named() {
        let mut h = good(0);
        h.failure_predicted = Some(true);
        h.reallocated = Reading::Known(7);
        let a = assess(&h);
        assert_eq!(a.verdict, Verdict::Failing);
        assert_eq!(
            a.reasons,
            [
                VerdictReason::FailurePredicted,
                VerdictReason::Reallocated(7)
            ]
        );
        assert_eq!(assess(&h), a, "same readings, same verdict");
    }

    #[test]
    fn sector_count_limit() {
        let unclear = Reading::Missing(Unavailable::UnclearSectorCount);
        assert_eq!(
            sector_count(None),
            Reading::Missing(Unavailable::NotReported)
        );
        for n in [0, 1, 65_535] {
            assert_eq!(sector_count(Some(n)), Reading::Known(n));
        }
        for n in [65_536, 0x0001_0000_0008, 0xFFFF_FFFF_FFFF] {
            assert_eq!(sector_count(Some(n)), unclear, "{n:#x}");
        }

        // Blocks "Good", also with a health report, and never causes "Caution".
        let mut h = good(0);
        h.reallocated = unclear;
        let a = assess(&h);
        assert_eq!(a.verdict, Verdict::NotAvailable);
        assert_eq!(
            a.reasons,
            [VerdictReason::NoReport(Unavailable::UnclearSectorCount)]
        );
        // Other attributes and rules still apply, and only they are named.
        h.pending = Reading::Known(3);
        assert_eq!(assess(&h).reasons, [VerdictReason::Pending(3)]);
        assert_eq!(assess(&h).verdict, Verdict::Caution);
        h.failure_predicted = Some(true);
        assert_eq!(assess(&h).verdict, Verdict::Failing);
    }

    #[test]
    fn unknown_nvme_bits_are_named_and_never_change_the_verdict() {
        for flags in [0x40u8, 0x80, 0xC0] {
            let mut h = good(0);
            h.nvme_warning = Some(flags);
            let a = assess(&h);
            assert_eq!(a.verdict, Verdict::Good);
            assert_eq!(a.reasons, [VerdictReason::UnknownWarningFlag]);
            assert!(!a.reasons[0].to_string().contains("no warnings"));
            assert!(h.only_unknown_warning_flag() && h.has_unknown_warning_flag());
            assert_ne!(h.smart_status().known(), Some(SmartStatus::NoWarning));

            // With a known bit, only the rule that matched is named.
            h.nvme_warning = Some(flags | 1);
            let a = assess(&h);
            assert_eq!(a.verdict, Verdict::Failing);
            assert_eq!(a.reasons, [VerdictReason::SpareLow]);
            assert!(!h.only_unknown_warning_flag() && h.has_unknown_warning_flag());
            h.nvme_warning = Some(flags | 2);
            assert_eq!(assess(&h).reasons, [VerdictReason::TemperatureWarning]);
        }
        let h = good(0);
        assert!(!h.has_unknown_warning_flag() && !h.only_unknown_warning_flag());
    }

    #[test]
    fn several_disks_take_the_worst_and_never_show_good_when_one_is_silent() {
        let d = combine("X".into(), vec![good(0), blank(1, DiskBus::Sata)]);
        assert_eq!((d.verdict, d.incomplete), (Verdict::NotAvailable, true));
        let mut bad = good(1);
        bad.nvme_warning = Some(1);
        let d = combine("X".into(), vec![blank(0, DiskBus::Sata), bad]);
        assert_eq!((d.verdict, d.incomplete), (Verdict::Failing, true));
        assert_eq!(combine("X".into(), vec![]).verdict, Verdict::NotAvailable);
    }

    #[test]
    fn who_says_needs_administrator() {
        assert!(may_report_more(&blank(0, DiskBus::Sata)));
        assert!(may_report_more(&blank(0, DiskBus::Usb)));
        assert!(!may_report_more(&blank(0, DiskBus::Nvme)));
        let refused = DiskHealth::nothing(0, DiskBus::Unknown, Unavailable::AccessRefused);
        assert!(may_report_more(&refused));
        for why in [Unavailable::NoAnswer, Unavailable::VirtualDisk] {
            assert!(!may_report_more(&DiskHealth::nothing(
                0,
                DiskBus::Sata,
                why
            )));
        }
        assert!(!may_report_more(&good(0)));
    }

    /// Made-up disks: 0 NVMe good, 1 silent SATA, 2 answers when the test lets it, 3 silent
    /// USB.
    #[derive(Default)]
    struct Probe {
        reads: AtomicU32,
        elevated_reads: AtomicU32,
        /// Disk 2 says on the first channel that it was asked, then waits on the second.
        gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    }

    /// A probe whose disk 2 stays silent until the returned sender is used or dropped.
    fn stuck_probe() -> (Arc<Probe>, Receiver<()>, Sender<()>) {
        let (asked_tx, asked_rx) = channel();
        let (release_tx, release_rx) = channel();
        let probe = Arc::new(Probe::default());
        *lock(&probe.gate) = Some((asked_tx, release_rx));
        (probe, asked_rx, release_tx)
    }

    impl HealthProbe for Probe {
        fn disks_of(&self, drive: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
            Ok(match drive.root.to_str() {
                Some("A") | Some("B") => vec![0],
                Some("S") => vec![1],
                Some("H") => vec![2],
                Some("U") => vec![3, 3],
                _ => return Err(Unavailable::NotSupported),
            })
        }
        fn read_disk(&self, disk: u32) -> DiskHealth {
            self.reads.fetch_add(1, Ordering::SeqCst);
            match disk {
                0 => good(0),
                1 => blank(1, DiskBus::Sata),
                2 => {
                    let gate = lock(&self.gate).take();
                    if let Some((asked, release)) = gate {
                        let _ = asked.send(());
                        let _ = release.recv();
                    }
                    good(2)
                }
                _ => blank(disk, DiskBus::Usb),
            }
        }
        fn read_disk_elevated(&self, mut normal: DiskHealth) -> DiskHealth {
            self.elevated_reads.fetch_add(1, Ordering::SeqCst);
            if normal.disk == 1 {
                normal.reallocated = Reading::Known(0);
            }
            normal
        }
    }

    fn drive(root: &str, kind: DriveKind) -> DriveInfo {
        DriveInfo {
            root: root.into(),
            label: None,
            kind,
            total_bytes: 1,
            free_bytes: 1,
        }
    }

    fn collect(rx: Receiver<HealthEvent>) -> HashMap<String, DriveHealth> {
        let next = || rx.recv_timeout(HANG).expect("the reading ends");
        let mut out = HashMap::new();
        while let HealthEvent::Drive(d) = next() {
            out.insert(d.root.to_string_lossy().into_owned(), d);
        }
        out
    }

    fn service_with(probe: &Arc<Probe>, elevated: bool, timeout: Duration) -> HealthReader {
        HealthReader::new(probe.clone(), elevated, vec!["C".into()], timeout)
    }

    /// For tests that are not about the time limit: it never expires on a busy PC.
    fn service(probe: &Arc<Probe>, elevated: bool) -> HealthReader {
        service_with(probe, elevated, HANG)
    }

    #[test]
    fn shared_disk_is_asked_once_and_network_and_cloud_never() {
        let probe = Arc::new(Probe::default());
        let mut google = drive("G", DriveKind::Unknown);
        google.label = Some("Google Drive".into());
        let got = collect(service(&probe, false).read(vec![
            drive("A", DriveKind::Ssd),
            drive("B", DriveKind::Ssd),
            drive("N", DriveKind::Network),
            drive("C", DriveKind::Ssd),
            google,
        ]));
        assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
        assert_eq!(got["A"].disks, got["B"].disks);
        assert_eq!(got["A"].verdict, Verdict::Good);
        for root in ["N", "C", "G"] {
            assert_eq!(got[root].unavailable, Some(Unavailable::NetworkOrCloud));
        }
    }

    #[test]
    fn a_silent_disk_times_out_delays_no_one_and_is_not_asked_twice() {
        // Delays no one: with a limit that cannot expire here, the answering drive arrives
        // while the other disk is still silent.
        let (probe, _asked, release) = stuck_probe();
        let rx = service(&probe, false)
            .read(vec![drive("H", DriveKind::Hdd), drive("A", DriveKind::Ssd)]);
        let first = rx.recv_timeout(HANG / 2).unwrap();
        assert!(matches!(first, HealthEvent::Drive(d) if d.root.to_str() == Some("A")));
        drop(release);
        collect(rx);

        // Times out: the reading ends at its limit although the disk has not answered.
        // The limit also covers finding the disk behind the letter, on a thread of its own. A PC
        // so busy that this takes the whole limit leaves nothing to check, so such an attempt is
        // repeated with a fresh service. A service that ignored its own limit fails every attempt.
        let limit = Duration::from_secs(2);
        let (probe, asked, release, mut s, got) = (0..5)
            .find_map(|_| {
                let (probe, asked, release) = stuck_probe();
                let s = service_with(&probe, false, limit);
                let started = Instant::now();
                let got = collect(s.read(vec![drive("H", DriveKind::Hdd)]));
                let took = started.elapsed();
                assert!(took >= limit);
                (!got["H"].disks.is_empty() && took < HEALTH_TIMEOUT)
                    .then_some((probe, asked, release, s, got))
            })
            .expect("the disk is found and the reading ends at its own limit");
        let h = &got["H"].disks[0].health;
        assert_eq!(h.unavailable, Some(Unavailable::NoAnswer));
        assert!(!got["H"].needs_administrator());

        // Not asked twice while the first request is pending.
        // The silent disk is answered at once, so a long limit here only protects finding it.
        asked.recv_timeout(HANG).unwrap();
        s.timeout = HANG;
        let again = collect(s.read(vec![drive("H", DriveKind::Hdd)]));
        assert_eq!(
            again["H"].disks[0].health.unavailable,
            Some(Unavailable::NoAnswer)
        );
        assert_eq!(probe.reads.load(Ordering::SeqCst), 1);
        drop(release);
    }

    #[test]
    fn an_unclear_count_is_the_reason_even_when_nothing_else_was_read() {
        struct Packed;
        impl HealthProbe for Packed {
            fn disks_of(&self, _: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
                Ok(vec![0])
            }
            fn read_disk(&self, disk: u32) -> DiskHealth {
                blank(disk, DiskBus::Usb)
            }
            fn read_disk_elevated(&self, mut normal: DiskHealth) -> DiskHealth {
                normal.reallocated = sector_count(Some(65_536));
                normal
            }
        }
        let h = read_one(&Packed, true, 0);
        assert_eq!(h.unavailable, Some(Unavailable::UnclearSectorCount));
        let d = combine("U".into(), vec![h]);
        assert_eq!(d.verdict, Verdict::NotAvailable);
        assert!(!d.needs_administrator());
    }

    #[test]
    fn elevated_route_only_for_drives_that_need_it() {
        let drives = || {
            vec![
                drive("A", DriveKind::Ssd),
                drive("S", DriveKind::Hdd),
                drive("U", DriveKind::Removable),
            ]
        };
        let probe = Arc::new(Probe::default());
        let got = collect(service(&probe, false).read(drives()));
        assert_eq!(probe.elevated_reads.load(Ordering::SeqCst), 0);
        assert!(got["S"].needs_administrator() && got["U"].needs_administrator());
        assert!(!got["A"].needs_administrator());
        assert_eq!(got["U"].disks.len(), 1);
        assert_eq!(got["S"].disks[0].health.wear_percent, Reading::DoesNotApply);
        let all: Vec<_> = got.into_values().collect();
        assert!(offer_run_as_administrator(true, false, &all));
        assert!(!offer_run_as_administrator(true, true, &all));
        assert!(!offer_run_as_administrator(false, false, &all));

        let probe = Arc::new(Probe::default());
        let got = collect(service(&probe, true).read(drives()));
        assert_eq!(probe.elevated_reads.load(Ordering::SeqCst), 2);
        assert!(got.values().all(|d| !d.needs_administrator()));
        assert_eq!(
            got["S"].disks[0].health.unavailable,
            Some(Unavailable::NotReported)
        );
        assert_eq!(got["S"].verdict, Verdict::NotAvailable);
        assert_eq!(
            got["U"].disks[0].health.unavailable,
            Some(Unavailable::NotSupported)
        );
    }
}
