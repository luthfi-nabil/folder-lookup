//! Acceptance tests H7 and H12 (F14, disk health) through the public API, with made-up disks.
//! No device is opened here. Parsing of recorded and damaged replies is tested next to the
//! private parsers in `src\platform\windows_health*.rs`.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use folder_lookup::core::contract::*;
use folder_lookup::core::health::{assess, offer_run_as_administrator, sector_count, HealthReader};
use folder_lookup::platform::HealthProbe;

/// Guard against hanging only.
const HANG: Duration = Duration::from_secs(60);

fn disk(n: u32, bus: DiskBus) -> DiskHealth {
    DiskHealth::nothing(n, bus, Unavailable::NotSupported)
}

fn good(n: u32) -> DiskHealth {
    let mut h = disk(n, DiskBus::Nvme);
    h.nvme_warning = Some(0);
    h.unavailable = None;
    h
}

/// A drive letter maps to the disks given; every request is recorded.
#[derive(Default)]
struct Fake {
    map: HashMap<&'static str, Vec<u32>>,
    disks: HashMap<u32, DiskHealth>,
    /// What the elevated route adds, per disk.
    elevated_adds: HashMap<u32, Reading<u64>>,
    mapped: Mutex<Vec<String>>,
    read: Mutex<Vec<u32>>,
    elevated_read: Mutex<Vec<u32>>,
    stall: HashMap<u32, Duration>,
    asks: AtomicU32,
}

impl HealthProbe for Fake {
    fn disks_of(&self, drive: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
        let root = drive.root.to_string_lossy().into_owned();
        self.mapped.lock().unwrap().push(root.clone());
        self.map
            .get(root.as_str())
            .cloned()
            .ok_or(Unavailable::Removed)
    }
    fn read_disk(&self, n: u32) -> DiskHealth {
        self.asks.fetch_add(1, Ordering::SeqCst);
        self.read.lock().unwrap().push(n);
        if let Some(d) = self.stall.get(&n) {
            std::thread::sleep(*d);
        }
        self.disks[&n].clone()
    }
    fn read_disk_elevated(&self, mut normal: DiskHealth) -> DiskHealth {
        self.elevated_read.lock().unwrap().push(normal.disk);
        if let Some(v) = self.elevated_adds.get(&normal.disk) {
            normal.reallocated = *v;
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

fn drain(rx: Receiver<HealthEvent>) -> Vec<DriveHealth> {
    let mut out = Vec::new();
    loop {
        match rx.recv_timeout(HANG).expect("the reading ends") {
            HealthEvent::Drive(d) => out.push(d),
            HealthEvent::Finished => return out,
        }
    }
}

fn by_root(list: Vec<DriveHealth>) -> HashMap<String, DriveHealth> {
    list.into_iter()
        .map(|d| (d.root.to_string_lossy().into_owned(), d))
        .collect()
}

fn read(fake: &Arc<Fake>, elevated: bool, drives: &[DriveInfo]) -> HashMap<String, DriveHealth> {
    let service = HealthReader::new(fake.clone(), elevated, vec!["Cl".into()], HANG);
    by_root(drain(service.read(drives.to_vec())))
}

#[test]
fn ac_14_1_the_four_health_words() {
    let words = [
        Verdict::Good,
        Verdict::Caution,
        Verdict::Failing,
        Verdict::NotAvailable,
    ]
    .map(Verdict::label);
    assert_eq!(words, ["Good", "Caution", "Failing", "Not available"]);
}

#[test]
fn ac_14_3_a_disk_that_reports_nothing_has_no_value_at_all() {
    let h = disk(0, DiskBus::Usb);
    assert_eq!(h.temperature_c.known(), None);
    for v in [
        h.power_on_hours,
        h.reallocated,
        h.pending,
        h.uncorrectable,
        h.media_errors,
    ] {
        assert_eq!(v, Reading::Missing(Unavailable::NotSupported));
    }
    assert_eq!(h.wear_percent.known(), None);
    assert_eq!(h.spare_percent.known(), None);
    assert_eq!(
        h.smart_status(),
        Reading::Missing(Unavailable::NotSupported)
    );
}

/// The whole rule table of `specs.md`, over every NVMe flag byte.
#[test]
fn ac_14_4_every_flag_byte_gives_the_table_verdict_and_the_same_one_twice() {
    for flags in 0..=255u8 {
        let mut h = good(0);
        h.nvme_warning = Some(flags);
        let want = if flags & 0b11_1101 != 0 {
            Verdict::Failing
        } else if flags & 0b10 != 0 {
            Verdict::Caution
        } else {
            Verdict::Good
        };
        let a = assess(&h);
        assert_eq!(a.verdict, want, "flags {flags:#010b}");
        assert_eq!(a, assess(&h));
        assert!(!a.reasons.is_empty());
        let named = (flags & 0b11_1111).count_ones() as usize;
        assert_eq!(a.reasons.len(), named.max(1), "flags {flags:#010b}");
    }
}

#[test]
fn ac_14_4_counts_wear_prediction_and_temperature_alone() {
    let mut h = good(0);
    for (wear, want) in [
        (0, Verdict::Good),
        (89, Verdict::Good),
        (90, Verdict::Caution),
        (250, Verdict::Caution),
    ] {
        h.wear_percent = Reading::Known(wear);
        assert_eq!(assess(&h).verdict, want, "wear {wear}");
    }
    let mut h = good(0);
    h.failure_predicted = Some(true);
    h.media_errors = Reading::Known(3);
    let a = assess(&h);
    assert_eq!(a.verdict, Verdict::Failing);
    assert_eq!(
        a.reasons,
        [
            VerdictReason::FailurePredicted,
            VerdictReason::MediaErrors(3)
        ]
    );
    // A temperature alone is never "Good".
    let mut h = disk(0, DiskBus::Sata);
    h.temperature_c = Reading::Known(25);
    assert_eq!(assess(&h).verdict, Verdict::NotAvailable);
}

#[test]
fn ac_14_22_a_sector_count_above_65535_is_not_a_count_and_never_allows_good() {
    let unclear = Reading::Missing(Unavailable::UnclearSectorCount);
    for attribute in 0..3 {
        for (raw, known, want) in [
            (0, true, Verdict::Good),
            (65_535, true, Verdict::Caution),
            (65_536, false, Verdict::NotAvailable),
            (0xFFFF_FFFF_FFFF, false, Verdict::NotAvailable),
        ] {
            let mut h = good(0);
            let value = sector_count(Some(raw));
            *[&mut h.reallocated, &mut h.pending, &mut h.uncorrectable][attribute] = value;
            let expected = if known { Reading::Known(raw) } else { unclear };
            assert_eq!(value, expected, "{raw}");
            assert_eq!(assess(&h).verdict, want, "attribute {attribute}, {raw}");
        }
    }
    // The other rules still apply.
    let mut h = good(0);
    h.reallocated = unclear;
    h.wear_percent = Reading::Known(90);
    assert_eq!(assess(&h).verdict, Verdict::Caution);
    h.failure_predicted = Some(true);
    assert_eq!(assess(&h).verdict, Verdict::Failing);
}

/// The texts on screen are tested next to `src\ui\health.rs`.
#[test]
fn ac_14_23_bits_6_and_7_never_change_the_verdict_and_are_not_called_no_warnings() {
    for known in 0..64u8 {
        for unknown in [0x40, 0x80, 0xC0] {
            let mut plain = good(0);
            plain.nvme_warning = Some(known);
            let mut flagged = good(0);
            flagged.nvme_warning = Some(known | unknown);
            let a = assess(&flagged);
            assert_eq!(a.verdict, assess(&plain).verdict);
            assert!(flagged.has_unknown_warning_flag());
            assert_eq!(flagged.only_unknown_warning_flag(), known == 0);
            if known == 0 {
                assert_eq!(a.reasons, [VerdictReason::UnknownWarningFlag]);
                let words = a.reasons[0].to_string();
                assert!(words.contains("does not know"), "{words}");
                assert!(
                    !words.contains("no warnings") && !words.contains("No problems reported"),
                    "{words}"
                );
            }
        }
    }
}

#[test]
fn ac_14_5_network_and_cloud_drives_are_never_touched() {
    let fake = Arc::new(Fake::default());
    let mut google = drive("Go", DriveKind::Unknown);
    google.label = Some("Google Drive".into());
    let got = read(
        &fake,
        false,
        &[
            drive("Net", DriveKind::Network),
            drive("Cl", DriveKind::Ssd),
            google,
        ],
    );
    assert!(
        fake.mapped.lock().unwrap().is_empty(),
        "no volume was opened"
    );
    assert_eq!(fake.asks.load(Ordering::SeqCst), 0);
    for d in got.values() {
        assert_eq!(d.unavailable, Some(Unavailable::NetworkOrCloud));
        assert_eq!(d.verdict, Verdict::NotAvailable);
        assert!(!d.needs_administrator());
    }
}

#[test]
fn ac_14_5_every_reason_has_words() {
    for why in [
        Unavailable::NeedsAdministrator,
        Unavailable::NotSupported,
        Unavailable::AccessRefused,
        Unavailable::NoAnswer,
        Unavailable::VirtualDisk,
        Unavailable::NetworkOrCloud,
        Unavailable::NotSupportedOnSystem,
        Unavailable::NotReported,
        Unavailable::Removed,
        Unavailable::Asleep,
    ] {
        assert!(!why.label().is_empty());
    }
    assert_eq!(
        Unavailable::NotSupportedOnSystem.label(),
        "not supported on this system yet"
    );
}

#[test]
fn ac_14_6_one_event_per_drive_then_finished_and_read_returns_at_once() {
    let fake = Arc::new(Fake {
        map: HashMap::from([("A", vec![0]), ("B", vec![1])]),
        disks: HashMap::from([(0, good(0)), (1, good(1))]),
        stall: HashMap::from([(1, Duration::from_millis(700))]),
        ..Fake::default()
    });
    let service = HealthReader::new(fake.clone(), false, Vec::new(), HANG);
    let started = Instant::now();
    let rx = service.read(vec![drive("A", DriveKind::Ssd), drive("B", DriveKind::Ssd)]);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "does not block"
    );
    let got = drain(rx);
    assert_eq!(got.len(), 2);
    // No polling of its own: the disks are asked again only when `read` is called again.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(fake.asks.load(Ordering::SeqCst), 2);
    drain(service.read(vec![drive("A", DriveKind::Ssd)]));
    assert_eq!(fake.asks.load(Ordering::SeqCst), 3);
}

#[test]
fn ac_14_7_a_silent_disk_is_given_up_after_the_limit() {
    assert_eq!(HEALTH_TIMEOUT, Duration::from_secs(5));
    let fake = Arc::new(Fake {
        map: HashMap::from([("Slow", vec![0]), ("Fast", vec![1])]),
        disks: HashMap::from([(0, good(0)), (1, good(1))]),
        stall: HashMap::from([(0, Duration::from_secs(30))]),
        ..Fake::default()
    });
    let limit = Duration::from_secs(3);
    let service = HealthReader::new(fake, false, Vec::new(), limit);
    let started = Instant::now();
    let got = drain(service.read(vec![
        drive("Slow", DriveKind::Hdd),
        drive("Fast", DriveKind::Ssd),
    ]));
    assert!(started.elapsed() >= limit && started.elapsed() < Duration::from_secs(20));
    assert_eq!(got[0].root.to_str(), Some("Fast"), "not delayed");
    assert_eq!(got[0].verdict, Verdict::Good);
    let slow = &got[1].disks[0].health;
    assert_eq!(slow.unavailable, Some(Unavailable::NoAnswer));
    assert_eq!(
        slow.unavailable.unwrap().label(),
        "the drive did not answer"
    );
}

#[test]
fn ac_14_10_shared_disks_are_asked_once_and_spanned_volumes_take_the_worst() {
    let mut worn = good(2);
    worn.wear_percent = Reading::Known(95);
    let fake = Arc::new(Fake {
        map: HashMap::from([
            ("C", vec![0]),
            ("D", vec![0]),
            ("Span", vec![0, 2]),
            ("Half", vec![0, 3]),
        ]),
        disks: HashMap::from([(0, good(0)), (2, worn), (3, disk(3, DiskBus::Nvme))]),
        ..Fake::default()
    });
    let got = read(
        &fake,
        false,
        &["C", "D", "Span", "Half"].map(|r| drive(r, DriveKind::Ssd)),
    );
    let mut asked = fake.read.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, [0, 2, 3], "each physical disk once");
    assert_eq!(got["C"].disks, got["D"].disks);
    assert_eq!(got["Span"].disks.len(), 2);
    assert_eq!(got["Span"].verdict, Verdict::Caution);
    assert_eq!(got["Half"].verdict, Verdict::NotAvailable);
    assert!(got["Half"].incomplete);
}

#[test]
fn ac_14_14_and_14_18_the_button_for_every_elevated_and_reason_combination() {
    let reasons = [
        Unavailable::NeedsAdministrator,
        Unavailable::NotSupported,
        Unavailable::AccessRefused,
        Unavailable::NoAnswer,
        Unavailable::VirtualDisk,
        Unavailable::NetworkOrCloud,
        Unavailable::NotSupportedOnSystem,
        Unavailable::NotReported,
        Unavailable::Removed,
        Unavailable::Asleep,
    ];
    for why in reasons {
        let health = DiskHealth::nothing(0, DiskBus::Sata, why);
        let drives = vec![folder_lookup::core::health::combine(
            "X".into(),
            vec![health],
        )];
        for can in [false, true] {
            for elevated in [false, true] {
                assert_eq!(
                    offer_run_as_administrator(can, elevated, &drives),
                    can && !elevated && why == Unavailable::NeedsAdministrator,
                    "{why:?} can={can} elevated={elevated}"
                );
            }
        }
    }
    assert!(!offer_run_as_administrator(true, false, &[]));
}

#[test]
fn ac_14_8_and_14_18_the_elevated_route_only_for_drives_that_need_it() {
    let refused = DiskHealth::nothing(4, DiskBus::Unknown, Unavailable::AccessRefused);
    let fake = Arc::new(Fake {
        map: HashMap::from([
            ("Nvme", vec![0]),
            ("Sata", vec![1]),
            ("Usb", vec![2]),
            ("Virt", vec![3]),
            ("Deny", vec![4]),
        ]),
        disks: HashMap::from([
            (0, good(0)),
            (1, disk(1, DiskBus::Sata)),
            (2, disk(2, DiskBus::Usb)),
            (
                3,
                DiskHealth::nothing(3, DiskBus::Virtual, Unavailable::VirtualDisk),
            ),
            (4, refused),
        ]),
        elevated_adds: HashMap::from([(1, Reading::Known(0))]),
        ..Fake::default()
    });
    let drives = ["Nvme", "Sata", "Usb", "Virt", "Deny"].map(|r| drive(r, DriveKind::Unknown));

    let normal = read(&fake, false, &drives);
    assert!(fake.elevated_read.lock().unwrap().is_empty());
    for (root, want) in [
        ("Nvme", false),
        ("Sata", true),
        ("Usb", true),
        ("Virt", false),
        ("Deny", true),
    ] {
        assert_eq!(normal[root].needs_administrator(), want, "{root}");
    }

    let elevated = read(&fake, true, &drives);
    let mut asked = fake.elevated_read.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, [1, 2, 4]);
    assert!(
        elevated.values().all(|d| !d.needs_administrator()),
        "never asks again"
    );
    let reason = |r: &str| elevated[r].disks[0].health.unavailable;
    assert_eq!(reason("Sata"), Some(Unavailable::NotReported));
    assert_eq!(reason("Usb"), Some(Unavailable::NotSupported));
    assert_eq!(
        Unavailable::NotSupported.label(),
        "not supported by this drive or its USB adapter"
    );
    assert_eq!(
        elevated["Sata"].verdict,
        Verdict::NotAvailable,
        "attributes alone"
    );
}

/// A source file with the `\` line continuations of its strings joined.
fn joined(rel: &str) -> String {
    let text = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel))
        .unwrap()
        .replace("\r\n", "\n");
    let mut parts = text.split("\\\n");
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        out.push_str(p.trim_start());
    }
    out
}

#[test]
fn ac_14_12_the_details_view_warns_advises_a_backup_and_offers_no_repair() {
    let ui = joined("src/ui/health.rs");
    let code = common::product_code(&ui);
    for words in [
        "does not guarantee that the drive will not fail",
        "Back up this drive soon.",
        "Back up this drive now, then replace it.",
    ] {
        assert!(code.contains(words), "{words}");
    }
    for bad in ["text(\"Repair", "text(\"Fix", "text(\"Self-test"] {
        assert!(!code.contains(bad), "{bad}");
    }
}

#[test]
fn ac_14_13_macos_and_linux_only_say_not_supported() {
    for file in ["src/platform/linux.rs", "src/platform/macos.rs"] {
        let code = joined(file);
        assert!(
            code.contains("Err(Unavailable::NotSupportedOnSystem)"),
            "{file}"
        );
        assert!(!code.contains("ioctl"), "{file} asks a device");
    }
}

#[test]
fn ac_14_15_the_text_beside_the_button_says_what_will_happen() {
    let ui = joined("src/ui/health.rs");
    for words in [
        "may report more health data with administrator rights",
        "restarts and uses these rights only to read drive health",
        "Scan results not saved in history are lost",
        "Not possible while a scan is running",
    ] {
        assert!(ui.contains(words), "{words}");
    }
}
