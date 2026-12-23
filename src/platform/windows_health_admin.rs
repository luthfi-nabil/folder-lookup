//! Disk health on Windows, the administrator route (F14, task H10).
//!
//! Used only when the app is already elevated, and only for disks that said "needs
//! administrator" on the normal route (`core::health` decides). It reads the SMART attribute
//! table and nothing else.
//!
//! * The commands are the closed list [`SmartRead`]: ATA B0h (SMART) with feature D0h (read
//!   data). No caller can pass a command, a feature or a buffer to send.
//! * `SMART_RCV_DRIVE_DATA` requires a handle with read and write access (AC-14.17). It is
//!   opened for one command and closed straight after. Nothing is written through it.
//! * No pass-through request is built: task H1 has not shown that one is needed or works.
//! * The thresholds (D1h) and logs (D5h) that the plan also permits are not read, because
//!   nothing yet proves what they would support.
//!
//! Attribute values alone never make a disk "Good" or "Failing".

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::SMART_RCV_DRIVE_DATA;
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::windows_health::{celsius, device_path, last_failure, u32_at, Device};
use crate::core::contract::{DiskBus, DiskHealth, Reading, Unavailable};
use crate::core::health::sector_count;

/// Every read this route can ask for.
#[derive(Debug, Clone, Copy)]
enum SmartRead {
    /// SMART read data: the 512-byte attribute table.
    Data,
}

impl SmartRead {
    const fn feature(self) -> u8 {
        match self {
            Self::Data => 0xD0,
        }
    }
}

/// The ATA SMART command.
const ATA_SMART: u8 = 0xB0;
const SECTOR: usize = 512;
/// `SENDCMDINPARAMS` without its one-byte buffer: no data goes to the drive.
const IN_LEN: usize = 32;
/// `SENDCMDOUTPARAMS`: a 16-byte header, then the sector.
const OUT_HEADER: usize = 16;
const OUT_LEN: usize = OUT_HEADER + SECTOR;
/// Power-on hours above this are another unit, not hours.
const MAX_HOURS: u64 = 200_000;

/// The request block of one read.
fn request(read: SmartRead) -> [u8; IN_LEN] {
    let mut b = [0u8; IN_LEN];
    // cBufferSize: how much may come back.
    b[..4].copy_from_slice(&(SECTOR as u32).to_le_bytes());
    // IDEREGS: features, sector count, sector number, cylinder low and high (the SMART
    // signature), drive/head, command.
    b[4..11].copy_from_slice(&[read.feature(), 1, 1, 0x4F, 0xC2, 0xA0, ATA_SMART]);
    b
}

/// Opens the disk, sends one read and closes it again.
fn transfer(disk: u32, read: SmartRead) -> Result<Vec<u8>, Unavailable> {
    let path = device_path(&format!("PhysicalDrive{disk}"));
    // SAFETY: `path` is NUL-terminated and lives for the call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_failure());
    }
    // Closed when this function returns.
    let device = Device(handle);
    let input = request(read);
    let mut out = vec![0u8; OUT_LEN];
    let mut returned = 0u32;
    // SAFETY: both buffers live for the call and their true lengths are passed.
    let ok = unsafe {
        DeviceIoControl(
            device.0,
            SMART_RCV_DRIVE_DATA,
            input.as_ptr().cast(),
            IN_LEN as u32,
            out.as_mut_ptr().cast(),
            OUT_LEN as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_failure());
    }
    out.truncate((returned as usize).min(OUT_LEN));
    Ok(out)
}

/// The sector of a `SENDCMDOUTPARAMS` reply with no driver or drive error.
fn parse_reply(reply: &[u8]) -> Option<&[u8]> {
    if reply.len() < OUT_LEN
        || (u32_at(reply, 0)? as usize) < SECTOR
        || reply[4] != 0
        || reply[5] != 0
    {
        return None;
    }
    reply.get(OUT_HEADER..OUT_LEN)
}

/// `(id, raw value)` of the attribute table: 30 entries of 12 bytes from byte 2, the raw
/// value in bytes 5 to 10 of each. The layout is a convention, so the table is used only when
/// all 512 bytes add up to 0 modulo 256. An all-zero sector passes that sum and is refused.
fn parse_attributes(sector: &[u8]) -> Option<Vec<(u8, u64)>> {
    if sector.len() != SECTOR || sector.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) != 0 {
        return None;
    }
    let attributes: Vec<(u8, u64)> = sector[2..2 + 30 * 12]
        .chunks_exact(12)
        .filter(|e| e[0] != 0)
        .map(|e| {
            let mut raw = [0u8; 8];
            raw[..6].copy_from_slice(&e[5..11]);
            (e[0], u64::from_le_bytes(raw))
        })
        .collect();
    (!attributes.is_empty()).then_some(attributes)
}

fn apply(h: &mut DiskHealth, attributes: &[(u8, u64)]) {
    const NONE: Unavailable = Unavailable::NotReported;
    let raw = |id: u8| attributes.iter().find(|a| a.0 == id).map(|a| a.1);
    let value = |v: Option<u64>| v.map_or(Reading::Missing(NONE), Reading::Known);
    h.temperature_c = match raw(194).or_else(|| raw(190)).map(|v| (v & 0xFF) as i32) {
        // A lowest byte of 0 cannot be told from "not filled in".
        Some(t) if t != 0 => celsius(t),
        _ => Reading::Missing(NONE),
    };
    h.power_on_hours = value(raw(9).filter(|h| *h <= MAX_HOURS));
    h.reallocated = sector_count(raw(5));
    h.pending = sector_count(raw(197));
    h.uncorrectable = sector_count(raw(198));
    // Maker-specific wear attributes are not interpreted.
    h.wear_percent = Reading::Missing(NONE);
}

/// Adds what the attribute table says to the normal reading. Anything that goes wrong leaves
/// the reading as it was.
pub(super) fn read(mut normal: DiskHealth) -> DiskHealth {
    if !matches!(normal.bus, DiskBus::Sata | DiskBus::Usb) {
        return normal;
    }
    if let Ok(reply) = transfer(normal.disk, SmartRead::Data) {
        if let Some(attributes) = parse_reply(&reply).and_then(parse_attributes) {
            apply(&mut normal, &attributes);
        }
    }
    normal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::Verdict;
    use crate::core::health::assess;

    /// A made-up reply with these attributes and a correct checksum.
    fn reply(attributes: &[(u8, u64)]) -> Vec<u8> {
        let mut r = vec![0u8; OUT_LEN];
        r[..4].copy_from_slice(&512u32.to_le_bytes());
        let sector = &mut r[OUT_HEADER..];
        sector[0] = 0x10;
        for (i, (id, raw)) in attributes.iter().enumerate() {
            let e = &mut sector[2 + i * 12..][..12];
            e[0] = *id;
            e[5..11].copy_from_slice(&raw.to_le_bytes()[..6]);
        }
        let sum = sector[..511]
            .iter()
            .fold(0u8, |sum, b| sum.wrapping_add(*b));
        sector[511] = 0u8.wrapping_sub(sum);
        r
    }

    fn disk() -> DiskHealth {
        DiskHealth::nothing(1, DiskBus::Sata, Unavailable::NotSupported)
    }

    fn parsed(r: &[u8]) -> Option<Vec<(u8, u64)>> {
        parse_reply(r).and_then(parse_attributes)
    }

    #[test]
    fn the_only_command_is_smart_read_data() {
        let b = request(SmartRead::Data);
        assert_eq!(b[4], 0xD0);
        assert_eq!(b[10], 0xB0);
        assert_eq!((b[7], b[8]), (0x4F, 0xC2));
        assert!(b[11..].iter().all(|x| *x == 0));
    }

    #[test]
    fn attributes_are_read_and_alone_never_say_good() {
        let r = reply(&[
            (5, 0),
            (9, 12_345),
            (190, 50),
            (194, 0x0030_0014_0023),
            (197, 0),
        ]);
        let mut h = disk();
        apply(&mut h, &parsed(&r).unwrap());
        assert_eq!(h.temperature_c, Reading::Known(35));
        assert_eq!(h.power_on_hours, Reading::Known(12_345));
        assert_eq!(h.reallocated, Reading::Known(0));
        assert_eq!(h.uncorrectable, Reading::Missing(Unavailable::NotReported));
        assert_eq!(assess(&h).verdict, Verdict::NotAvailable);

        let r = reply(&[(5, 8), (9, 200_001), (190, 40)]);
        let mut h = disk();
        apply(&mut h, &parsed(&r).unwrap());
        assert_eq!(
            h.temperature_c,
            Reading::Known(40),
            "190 when 194 is absent"
        );
        assert!(h.power_on_hours.known().is_none(), "implausible hours");
        assert_eq!(assess(&h).verdict, Verdict::Caution);
    }

    #[test]
    fn sector_counts_above_the_limit_are_not_counts() {
        let unclear = Reading::Missing(Unavailable::UnclearSectorCount);
        let mut h = disk();
        // The packed value of 5 has plausible low bits, which must not show.
        let r = reply(&[(5, 0x0001_0000_0008), (197, 65_535), (198, 65_536)]);
        apply(&mut h, &parsed(&r).unwrap());
        assert_eq!(h.reallocated, unclear);
        assert_eq!(h.pending, Reading::Known(65_535));
        assert_eq!(h.uncorrectable, unclear);
        assert_eq!(assess(&h).verdict, Verdict::Caution);

        let r = reply(&[(5, 65_536), (197, 0)]);
        let mut h = disk();
        apply(&mut h, &parsed(&r).unwrap());
        assert_eq!(h.uncorrectable, Reading::Missing(Unavailable::NotReported));
        assert_eq!(assess(&h).verdict, Verdict::NotAvailable);
    }

    #[test]
    fn bad_checksum_short_error_and_empty_replies_give_nothing() {
        let good = reply(&[(5, 8)]);
        assert!(parsed(&good).is_some());
        assert!(parsed(&good[..527]).is_none());
        for at in [4, 5, OUT_HEADER + 100] {
            let mut r = good.clone();
            r[at] ^= 1;
            assert!(parsed(&r).is_none(), "byte {at}");
        }
        let mut r = good.clone();
        r[..4].copy_from_slice(&256u32.to_le_bytes());
        assert!(parsed(&r).is_none());
        let mut zero = vec![0u8; OUT_LEN];
        zero[..4].copy_from_slice(&512u32.to_le_bytes());
        assert!(parsed(&zero).is_none(), "all zero");
    }

    #[test]
    fn nvme_and_other_buses_are_never_sent_the_command() {
        for bus in [DiskBus::Nvme, DiskBus::Virtual, DiskBus::Other] {
            let mut h = disk();
            h.bus = bus;
            // A disk number that does not exist: a send would change nothing anyway.
            h.disk = u32::MAX;
            assert_eq!(read(h.clone()), h);
        }
    }
}
