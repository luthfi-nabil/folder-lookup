//! Performance mode and normal mode, and the limits that go with them (task B6).
//!
//! * [`ModePlan`] chooses the number of scan threads, the thread priority and whether the item
//!   limit applies, from the mode, the scan kind, the drive kind and the core count
//!   (AC-4.1 to AC-4.5).
//! * [`ItemBudget`] counts items for the normal-mode limit: a notice at 200,000, a stop at
//!   500,000, counted per queued item and for full scans only (AC-4.3, AC-4.3a, AC-4.3b).
//! * [`MemoryGuard`] raises the 2 GB warning once and asks for a clean stop at 4 GB.
//!
//! All of it is plain arithmetic with no operating system calls, so it is tested with supplied
//! core counts and small limits.

use super::contract::{
    DriveKind, ScanKind, ScanMode, MEMORY_HARD_CAP_BYTES, MEMORY_WARNING_BYTES,
    NORMAL_MODE_ITEM_LIMIT, NORMAL_MODE_NOTICE_ITEMS,
};

/// The thresholds a scan uses. The defaults are the limits of `plan\specs.md`; tests use small
/// values so that a few files reach them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Normal mode stops a full scan at this many items (files and folders together).
    pub item_limit: u64,
    /// Normal mode shows the "limit is near" notice at this many items.
    pub notice_items: u64,
    pub memory_warning: u64,
    pub memory_cap: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            item_limit: NORMAL_MODE_ITEM_LIMIT,
            notice_items: NORMAL_MODE_NOTICE_ITEMS,
            memory_warning: MEMORY_WARNING_BYTES,
            memory_cap: MEMORY_HARD_CAP_BYTES,
        }
    }
}

/// How one queue item is scanned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModePlan {
    /// Number of scan threads, at least 1.
    pub threads: usize,
    /// Scan threads run at background priority (CPU and disk), normal mode only.
    pub background: bool,
    /// Item limit for this item: `Some` in normal mode for a full scan, otherwise `None`.
    pub item_limit: Option<u64>,
    /// Item count at which the notice is shown (only with a limit).
    pub notice_items: u64,
}

/// Chooses the plan.
///
/// * Normal mode: `max(1, cores / 4)` threads, never more than 4, background priority, the item
///   limit for full scans. On an HDD or an unknown drive at most 2 threads.
/// * Performance mode, SSD: one thread per core, normal priority, no limit.
/// * Performance mode, HDD (and unknown, removable, network): 2 threads on a machine with two or
///   more cores, otherwise 1. Folders are taken in discovery order, so reading stays mostly
///   sequential. Best effort (AC-4.5).
pub fn plan(
    mode: ScanMode,
    kind: ScanKind,
    drive: DriveKind,
    cores: usize,
    limits: &Limits,
) -> ModePlan {
    let cores = cores.max(1);
    let hdd_like = drive.behaves_like_hdd();
    match mode {
        ScanMode::Normal => {
            let mut threads = (cores / 4).clamp(1, 4);
            if hdd_like {
                threads = threads.min(2);
            }
            ModePlan {
                threads,
                background: true,
                item_limit: (kind == ScanKind::Full).then_some(limits.item_limit),
                notice_items: limits.notice_items,
            }
        }
        ScanMode::Performance => ModePlan {
            threads: if hdd_like { cores.min(2) } else { cores },
            background: false,
            item_limit: None,
            notice_items: limits.notice_items,
        },
    }
}

/// What [`ItemBudget::admit`] decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Admit {
    /// How many of the wanted items may be added now.
    pub allowed: u64,
    /// Set once, when the count first reaches the notice threshold: the item count then.
    pub notice: Option<u64>,
    /// True when an item was refused: the limit is reached and more items exist.
    pub limit_reached: bool,
}

/// Counts the items of one queue item against the normal-mode limit.
#[derive(Debug, Clone)]
pub struct ItemBudget {
    limit: Option<u64>,
    notice_at: u64,
    used: u64,
    notice_sent: bool,
}

impl ItemBudget {
    pub fn new(limit: Option<u64>, notice_at: u64) -> Self {
        Self {
            limit,
            notice_at,
            used: 0,
            notice_sent: false,
        }
    }

    /// Items counted so far.
    pub fn used(&self) -> u64 {
        self.used
    }

    /// Asks to add `wanted` items (files and folders; skipped folders and links do not count).
    /// With a limit, only as many as fit are allowed. The limit counts as reached only when an
    /// item had to be refused, so a tree of exactly 500,000 items is still complete.
    pub fn admit(&mut self, wanted: u64) -> Admit {
        let allowed = match self.limit {
            Some(limit) => wanted.min(limit.saturating_sub(self.used)),
            None => wanted,
        };
        self.used += allowed;
        let notice = (self.limit.is_some() && !self.notice_sent && self.used >= self.notice_at)
            .then(|| {
                self.notice_sent = true;
                self.used
            });
        Admit {
            allowed,
            notice,
            limit_reached: allowed < wanted,
        }
    }
}

/// What [`MemoryGuard::check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryStatus {
    Ok,
    /// First time at or above the warning level. Reported once.
    Warning(u64),
    /// At or above the hard cap: stop cleanly and mark the result partial.
    Stop,
}

/// Watches the memory a scan holds (2 GB warning, 4 GB clean stop).
#[derive(Debug, Clone)]
pub struct MemoryGuard {
    warning: u64,
    cap: u64,
    warned: bool,
}

impl MemoryGuard {
    pub fn new(limits: &Limits) -> Self {
        Self {
            warning: limits.memory_warning,
            cap: limits.memory_cap,
            warned: false,
        }
    }

    pub fn check(&mut self, bytes: u64) -> MemoryStatus {
        if bytes >= self.cap {
            MemoryStatus::Stop
        } else if bytes >= self.warning && !self.warned {
            self.warned = true;
            MemoryStatus::Warning(bytes)
        } else {
            MemoryStatus::Ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(mode: ScanMode, kind: ScanKind, drive: DriveKind, cores: usize) -> ModePlan {
        plan(mode, kind, drive, cores, &Limits::default())
    }

    #[test]
    fn normal_mode_uses_a_quarter_of_the_cores_capped_at_four() {
        // AC-4.3: max(1, cores / 4), never more than 4.
        let t = |cores| p(ScanMode::Normal, ScanKind::Full, DriveKind::Ssd, cores).threads;
        assert_eq!(t(1), 1);
        assert_eq!(t(2), 1);
        assert_eq!(t(4), 1);
        assert_eq!(t(8), 2);
        assert_eq!(t(12), 3);
        assert_eq!(t(16), 4);
        assert_eq!(t(64), 4);
        assert_eq!(t(0), 1, "an unknown core count never gives zero threads");
    }

    #[test]
    fn normal_mode_is_background_with_the_limit_for_full_scans_only() {
        let full = p(ScanMode::Normal, ScanKind::Full, DriveKind::Ssd, 12);
        assert!(full.background);
        assert_eq!(full.item_limit, Some(500_000));
        assert_eq!(full.notice_items, 200_000);
        // AC-4.3b: quick scans have no limit.
        let quick = p(ScanMode::Normal, ScanKind::Quick, DriveKind::Ssd, 12);
        assert_eq!(quick.item_limit, None);
        assert!(quick.background);
    }

    #[test]
    fn performance_mode_on_ssd_uses_every_core_at_normal_priority() {
        let x = p(ScanMode::Performance, ScanKind::Full, DriveKind::Ssd, 12);
        assert_eq!(x.threads, 12);
        assert!(!x.background);
        assert_eq!(x.item_limit, None);
    }

    #[test]
    fn hdd_like_drives_get_few_threads() {
        // AC-4.5.
        for d in [
            DriveKind::Hdd,
            DriveKind::Unknown,
            DriveKind::Removable,
            DriveKind::Network,
        ] {
            assert_eq!(p(ScanMode::Performance, ScanKind::Full, d, 12).threads, 2);
            assert_eq!(p(ScanMode::Performance, ScanKind::Full, d, 1).threads, 1);
            assert_eq!(p(ScanMode::Normal, ScanKind::Full, d, 64).threads, 2);
            assert_eq!(p(ScanMode::Normal, ScanKind::Full, d, 4).threads, 1);
        }
    }

    #[test]
    fn budget_notice_once_then_stop_exactly_at_the_limit() {
        let mut b = ItemBudget::new(Some(10), 4);
        let a = b.admit(3);
        assert_eq!((a.allowed, a.notice, a.limit_reached), (3, None, false));
        let a = b.admit(2);
        assert_eq!((a.allowed, a.notice, a.limit_reached), (2, Some(5), false));
        let a = b.admit(2);
        assert_eq!((a.allowed, a.notice), (2, None), "the notice comes once");
        // 7 used, 3 left: 5 wanted, 3 fit, the rest is refused.
        let a = b.admit(5);
        assert_eq!((a.allowed, a.limit_reached), (3, true));
        assert_eq!(b.used(), 10);
        let a = b.admit(1);
        assert_eq!((a.allowed, a.limit_reached), (0, true));
    }

    #[test]
    fn a_tree_of_exactly_the_limit_is_complete() {
        let mut b = ItemBudget::new(Some(10), 100);
        let a = b.admit(10);
        assert!(!a.limit_reached);
        let a = b.admit(0);
        assert!(!a.limit_reached, "an empty folder is no reason to stop");
    }

    #[test]
    fn no_limit_means_no_notice_and_no_stop() {
        let mut b = ItemBudget::new(None, 4);
        let a = b.admit(1_000_000);
        assert_eq!(
            (a.allowed, a.notice, a.limit_reached),
            (1_000_000, None, false)
        );
    }

    #[test]
    fn memory_warning_once_then_stop() {
        let limits = Limits {
            memory_warning: 100,
            memory_cap: 200,
            ..Limits::default()
        };
        let mut g = MemoryGuard::new(&limits);
        assert_eq!(g.check(50), MemoryStatus::Ok);
        assert_eq!(g.check(100), MemoryStatus::Warning(100));
        assert_eq!(g.check(150), MemoryStatus::Ok, "warned once");
        assert_eq!(g.check(200), MemoryStatus::Stop);
        assert_eq!(g.check(500), MemoryStatus::Stop);
    }

    #[test]
    fn default_limits_match_the_specs() {
        let l = Limits::default();
        assert_eq!(l.item_limit, 500_000);
        assert_eq!(l.notice_items, 200_000);
        assert_eq!(l.memory_warning, 2 * 1024 * 1024 * 1024);
        assert_eq!(l.memory_cap, 4 * 1024 * 1024 * 1024);
    }
}
