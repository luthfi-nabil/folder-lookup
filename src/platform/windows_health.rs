//! Disk health on Windows, the route that needs no administrator rights (F14, task H4).
//!
//! Every handle is opened with desired access 0, which allows queries only. The requests are
//! the closed list of `plan\specs.md`: the two disk-mapping queries,
//! `IOCTL_STORAGE_QUERY_PROPERTY` (standard query) and `IOCTL_STORAGE_PREDICT_FAILURE`.
//! Nothing is ever written to a disk.
//!
//! Replies are parsed from bytes with every length and offset checked. What has not been
//! proved on a real drive (task H1) is not turned into a value: see [`PROVEN`].

use std::ffi::c_void;
use std::mem::size_of;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_DEVICE_NOT_CONNECTED,
    ERROR_FILE_NOT_FOUND, ERROR_NOT_READY, ERROR_NO_SUCH_DEVICE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    NVMeDataTypeLogPage, PropertyStandardQuery, ProtocolTypeNvme, StorageDeviceProperty,
    StorageDeviceProtocolSpecificProperty, StorageDeviceTemperatureProperty,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_PREDICT_FAILURE, IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use super::HealthProbe;
use crate::core::contract::{DiskBus, DiskHealth, DriveInfo, Reading, Unavailable};

/// What a real drive has confirmed. Task H1 has not been run (no SATA or USB drive was
/// connected), so nothing outside NVMe is trusted to reassure.
#[derive(Debug, Clone, Copy)]
pub(super) struct Proven {
    /// A clear failure-prediction flag on a non-NVMe disk really is the drive's answer. Until
    /// then a clear flag is not shown as "Good"; a set flag is always reported.
    pub prediction_clear: bool,
    /// The temperature property gives the right value on a non-NVMe disk.
    pub temperature_property: bool,
}

pub(super) const PROVEN: Proven = Proven {
    prediction_clear: false,
    temperature_property: false,
};

const NVME_LOG_HEALTH: u32 = 2;
const NVME_LOG_LEN: usize = 512;
/// `STORAGE_PROTOCOL_SPECIFIC_DATA`.
const PROTOCOL_DATA_LEN: usize = 40;
/// `STORAGE_PREDICT_FAILURE`: the flag and 512 vendor bytes (not read).
const PREDICT_LEN: usize = 516;
/// The fixed start of `STORAGE_DEVICE_DESCRIPTOR`, up to the bus type. The reply is cut here
/// on purpose: the serial number text lies after it and never reaches the app (AC-14.11).
const DESCRIPTOR_LEN: usize = 32;
const TEMPERATURE_LEN: usize = 40;
const MAX_EXTENTS: usize = 64;
const FILE_DEVICE_DISK: u32 = 7;

pub(super) fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

pub(super) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A counter of 16 bytes, capped at `u64::MAX`.
fn u128_at(b: &[u8], at: usize) -> Option<u64> {
    let v = u128::from_le_bytes(b.get(at..at + 16)?.try_into().ok()?);
    Some(u64::try_from(v).unwrap_or(u64::MAX))
}

/// A temperature outside -40 to 150 degrees Celsius is not a temperature.
pub(super) fn celsius(value: i32) -> Reading<i16> {
    if (-40..=150).contains(&value) {
        Reading::Known(value as i16)
    } else {
        Reading::Missing(Unavailable::NotReported)
    }
}

/// The bus type of a `STORAGE_DEVICE_DESCRIPTOR`.
pub(super) fn parse_bus(reply: &[u8]) -> Option<DiskBus> {
    if reply.len() < DESCRIPTOR_LEN {
        return None;
    }
    Some(match u32_at(reply, 28)? {
        0 => DiskBus::Unknown,
        3 | 11 => DiskBus::Sata,
        7 => DiskBus::Usb,
        9 => DiskBus::Network,
        // Virtual, file backed virtual, storage spaces.
        14..=16 => DiskBus::Virtual,
        17 => DiskBus::Nvme,
        _ => DiskBus::Other,
    })
}

/// Disk numbers of a `VOLUME_DISK_EXTENTS` reply: a count, then 24-byte extents from byte 8.
pub(super) fn parse_extents(reply: &[u8]) -> Option<Vec<u32>> {
    let count = u32_at(reply, 0)? as usize;
    if count == 0 || count > MAX_EXTENTS || reply.len() < 8 + count * 24 {
        return None;
    }
    (0..count).map(|i| u32_at(reply, 8 + i * 24)).collect()
}

/// The disk number of a `STORAGE_DEVICE_NUMBER` reply, for disks only.
pub(super) fn parse_device_number(reply: &[u8]) -> Option<u32> {
    if reply.len() < 12 || u32_at(reply, 0)? != FILE_DEVICE_DISK {
        return None;
    }
    u32_at(reply, 4)
}

/// The 512 log bytes of a `STORAGE_PROTOCOL_DATA_DESCRIPTOR` reply.
pub(super) fn parse_protocol_reply(reply: &[u8]) -> Option<&[u8]> {
    let descriptor = 8 + PROTOCOL_DATA_LEN;
    if u32_at(reply, 0)? as usize != descriptor || u32_at(reply, 4)? as usize != descriptor {
        return None;
    }
    let offset = u32_at(reply, 8 + 16)? as usize;
    let length = u32_at(reply, 8 + 20)? as usize;
    if offset < PROTOCOL_DATA_LEN || length < NVME_LOG_LEN {
        return None;
    }
    let start = 8usize.checked_add(offset)?;
    reply.get(start..start.checked_add(NVME_LOG_LEN)?)
}

/// Puts an NVMe health log into `h`. False, leaving `h` alone, for a short log, or one that is
/// all 00h or all FFh.
pub(super) fn apply_nvme_log(h: &mut DiskHealth, log: &[u8]) -> bool {
    let filled = |v: u8| log.iter().all(|b| *b == v);
    if log.len() < NVME_LOG_LEN || filled(0) || filled(0xFF) {
        return false;
    }
    let percent = |v: u8| {
        if v <= 100 {
            Reading::Known(u32::from(v))
        } else {
            Reading::Missing(Unavailable::NotReported)
        }
    };
    h.nvme_warning = Some(log[0]);
    let kelvin = i32::from(u16::from_le_bytes([log[1], log[2]]));
    h.temperature_c = if kelvin == 0 {
        Reading::Missing(Unavailable::NotReported)
    } else {
        celsius(kelvin - 273)
    };
    h.spare_percent = percent(log[3]);
    h.spare_threshold = percent(log[4]);
    h.wear_percent = Reading::Known(u32::from(log[5]));
    let counter =
        |at| u128_at(log, at).map_or(Reading::Missing(Unavailable::NotReported), Reading::Known);
    h.power_on_hours = counter(128);
    h.media_errors = counter(160);
    h.reallocated = Reading::DoesNotApply;
    h.pending = Reading::DoesNotApply;
    h.uncorrectable = Reading::DoesNotApply;
    h.unavailable = None;
    true
}

/// Composite temperature of a `STORAGE_TEMPERATURE_DATA_DESCRIPTOR`: the first entry, at
/// byte 24, when it is sensor 0.
pub(super) fn parse_temperature(reply: &[u8]) -> Option<i16> {
    if reply.len() < TEMPERATURE_LEN || u16_at(reply, 12)? == 0 || u16_at(reply, 24)? != 0 {
        return None;
    }
    celsius(i32::from(u16_at(reply, 26)? as i16)).known()
}

/// The flag of a `STORAGE_PREDICT_FAILURE` reply.
pub(super) fn parse_prediction(reply: &[u8]) -> Option<bool> {
    if reply.len() < PREDICT_LEN {
        return None;
    }
    Some(u32_at(reply, 0)? != 0)
}

/// What a non-NVMe disk starts from: values it cannot give on this route are missing, and the
/// NVMe-only ones do not apply.
pub(super) fn blank_ata(disk: u32, bus: DiskBus, why: Unavailable) -> DiskHealth {
    let mut h = DiskHealth::nothing(disk, bus, why);
    h.spare_percent = Reading::DoesNotApply;
    h.spare_threshold = Reading::DoesNotApply;
    h.media_errors = Reading::DoesNotApply;
    h
}

/// Applies the failure-prediction answer of a non-NVMe disk.
pub(super) fn apply_prediction(h: &mut DiskHealth, predicted: bool, proven: Proven) {
    if predicted || proven.prediction_clear {
        h.failure_predicted = Some(predicted);
        h.unavailable = None;
    }
}

/// Why a request failed, from the Windows error code.
pub(super) fn failure(code: u32) -> Unavailable {
    match code {
        ERROR_ACCESS_DENIED => Unavailable::AccessRefused,
        ERROR_FILE_NOT_FOUND
        | ERROR_NOT_READY
        | ERROR_DEVICE_NOT_CONNECTED
        | ERROR_NO_SUCH_DEVICE => Unavailable::Removed,
        _ => Unavailable::NotSupported,
    }
}

pub(super) fn last_failure() -> Unavailable {
    // SAFETY: reads the calling thread's last error.
    failure(unsafe { GetLastError() })
}

/// A device handle that is closed on drop.
pub(super) struct Device(pub(super) HANDLE);

impl Device {
    /// Opens `\\.\<name>` with no read or write access: queries only.
    fn query_only(name: &str) -> Result<Self, Unavailable> {
        let path = device_path(name);
        // SAFETY: `path` is NUL-terminated and lives for the call.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(last_failure())
        } else {
            Ok(Self(handle))
        }
    }

    /// One query. Private: only the functions below choose the request.
    fn query(&self, code: u32, input: &[u8], out_len: usize) -> Result<Vec<u8>, Unavailable> {
        let mut out = vec![0u8; out_len];
        let mut returned = 0u32;
        let in_ptr: *const c_void = if input.is_empty() {
            std::ptr::null()
        } else {
            input.as_ptr().cast()
        };
        // SAFETY: both buffers live for the call and their true lengths are passed.
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                in_ptr,
                input.len() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_failure());
        }
        out.truncate((returned as usize).min(out_len));
        Ok(out)
    }

    fn property(&self, id: i32, extra: &[u8], out_len: usize) -> Result<Vec<u8>, Unavailable> {
        let mut input = Vec::with_capacity(8 + extra.len().max(4));
        input.extend_from_slice(&id.to_le_bytes());
        input.extend_from_slice(&PropertyStandardQuery.to_le_bytes());
        input.extend_from_slice(extra);
        input.resize(input.len().max(12), 0);
        self.query(IOCTL_STORAGE_QUERY_PROPERTY, &input, out_len)
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateFileW` and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn device_path(name: &str) -> Vec<u16> {
    format!("\\\\.\\{name}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

/// The `STORAGE_PROTOCOL_SPECIFIC_DATA` that asks for the NVMe health log, with room for it.
fn nvme_log_request() -> Vec<u8> {
    let mut extra = vec![0u8; PROTOCOL_DATA_LEN + NVME_LOG_LEN];
    for (at, value) in [
        (0, ProtocolTypeNvme as u32),
        (4, NVMeDataTypeLogPage as u32),
        (8, NVME_LOG_HEALTH),
        (16, PROTOCOL_DATA_LEN as u32),
        (20, NVME_LOG_LEN as u32),
    ] {
        extra[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    extra
}

fn temperature_of(device: &Device) -> Option<i16> {
    let reply = device
        .property(StorageDeviceTemperatureProperty, &[], 512)
        .ok()?;
    parse_temperature(&reply)
}

fn read_nvme(device: &Device, disk: u32) -> DiskHealth {
    let mut h = DiskHealth::nothing(disk, DiskBus::Nvme, Unavailable::NotSupported);
    h.reallocated = Reading::DoesNotApply;
    h.pending = Reading::DoesNotApply;
    h.uncorrectable = Reading::DoesNotApply;
    let out_len = 8 + PROTOCOL_DATA_LEN + NVME_LOG_LEN;
    match device.property(
        StorageDeviceProtocolSpecificProperty,
        &nvme_log_request(),
        out_len,
    ) {
        Ok(reply) => {
            if let Some(log) = parse_protocol_reply(&reply) {
                apply_nvme_log(&mut h, log);
            }
        }
        Err(why) => h.unavailable = Some(why),
    }
    if h.temperature_c.known().is_none() {
        if let Some(t) = temperature_of(device) {
            h.temperature_c = Reading::Known(t);
        }
    }
    h
}

/// SATA, USB and everything else: failure prediction only.
fn read_other(device: &Device, disk: u32, bus: DiskBus) -> DiskHealth {
    let mut h = blank_ata(disk, bus, Unavailable::NotSupported);
    match device.query(IOCTL_STORAGE_PREDICT_FAILURE, &[], PREDICT_LEN) {
        Ok(reply) => {
            if let Some(predicted) = parse_prediction(&reply) {
                apply_prediction(&mut h, predicted, PROVEN);
            }
        }
        Err(why) => h.unavailable = Some(why),
    }
    if PROVEN.temperature_property {
        if let Some(t) = temperature_of(device) {
            h.temperature_c = Reading::Known(t);
        }
    }
    h
}

pub struct WindowsHealth;

impl HealthProbe for WindowsHealth {
    fn disks_of(&self, drive: &DriveInfo) -> Result<Vec<u32>, Unavailable> {
        // Only drive letters are listed by this platform.
        let letter = drive
            .root
            .to_str()
            .and_then(|r| r.chars().next())
            .filter(char::is_ascii_alphabetic)
            .ok_or(Unavailable::NotSupported)?;
        let volume = Device::query_only(&format!("{letter}:"))?;
        if let Ok(reply) = volume.query(
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            &[],
            8 + MAX_EXTENTS * 24,
        ) {
            if let Some(disks) = parse_extents(&reply) {
                return Ok(disks);
            }
        }
        let reply = volume.query(IOCTL_STORAGE_GET_DEVICE_NUMBER, &[], size_of::<[u32; 3]>())?;
        parse_device_number(&reply)
            .map(|n| vec![n])
            .ok_or(Unavailable::NotSupported)
    }

    fn read_disk(&self, disk: u32) -> DiskHealth {
        let failed = |why| DiskHealth::nothing(disk, DiskBus::Unknown, why);
        let device = match Device::query_only(&format!("PhysicalDrive{disk}")) {
            Ok(d) => d,
            Err(why) => return failed(why),
        };
        let bus = match device.property(StorageDeviceProperty, &[], DESCRIPTOR_LEN) {
            Ok(reply) => match parse_bus(&reply) {
                Some(bus) => bus,
                None => return failed(Unavailable::NotSupported),
            },
            Err(why) => return failed(why),
        };
        match bus {
            DiskBus::Virtual => DiskHealth::nothing(disk, bus, Unavailable::VirtualDisk),
            DiskBus::Network => DiskHealth::nothing(disk, bus, Unavailable::NetworkOrCloud),
            DiskBus::Nvme => read_nvme(&device, disk),
            _ => read_other(&device, disk, bus),
        }
    }

    fn read_disk_elevated(&self, normal: DiskHealth) -> DiskHealth {
        super::windows_health_admin::read(normal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::Verdict;
    use crate::core::health::assess;

    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn log() -> Vec<u8> {
        let mut l = vec![0u8; 512];
        l[1..3].copy_from_slice(&(273u16 + 41).to_le_bytes());
        l[3] = 100;
        l[4] = 10;
        l[5] = 3;
        put32(&mut l, 128, 1234);
        l
    }

    fn reply(log: &[u8]) -> Vec<u8> {
        let mut r = vec![0u8; 48 + 512];
        put32(&mut r, 0, 48);
        put32(&mut r, 4, 48);
        put32(&mut r, 8 + 16, 40);
        put32(&mut r, 8 + 20, 512);
        r[48..].copy_from_slice(log);
        r
    }

    #[test]
    fn nvme_log_is_read_field_by_field() {
        let mut h = DiskHealth::nothing(0, DiskBus::Nvme, Unavailable::NotSupported);
        let r = reply(&log());
        assert!(apply_nvme_log(&mut h, parse_protocol_reply(&r).unwrap()));
        assert_eq!(h.temperature_c, Reading::Known(41));
        assert_eq!(h.power_on_hours, Reading::Known(1234));
        assert_eq!(h.wear_percent, Reading::Known(3));
        assert_eq!(h.spare_percent, Reading::Known(100));
        assert_eq!(h.spare_threshold, Reading::Known(10));
        assert_eq!(h.media_errors, Reading::Known(0));
        assert_eq!(h.reallocated, Reading::DoesNotApply);
        assert_eq!(assess(&h).verdict, Verdict::Good);
        // Huge counters are capped, wear may pass 100, 0 kelvin is no temperature.
        let mut l = log();
        l[1..3].copy_from_slice(&[0, 0]);
        l[3] = 200;
        l[5] = 130;
        l[160..176].fill(0xFF);
        assert!(apply_nvme_log(&mut h, &l));
        assert_eq!(h.media_errors, Reading::Known(u64::MAX));
        assert_eq!(h.wear_percent, Reading::Known(130));
        assert!(h.temperature_c.known().is_none() && h.spare_percent.known().is_none());
    }

    #[test]
    fn short_empty_and_wrong_replies_give_nothing() {
        let good = reply(&log());
        assert!(parse_protocol_reply(&good[..559]).is_none());
        for (at, v) in [(0, 40), (4, 0), (24, 8), (24, u32::MAX), (28, 256)] {
            let mut r = good.clone();
            put32(&mut r, at, v);
            assert!(parse_protocol_reply(&r).is_none(), "{at} = {v}");
        }
        let mut h = DiskHealth::nothing(0, DiskBus::Nvme, Unavailable::NotSupported);
        assert!(!apply_nvme_log(&mut h, &[0; 512]));
        assert!(!apply_nvme_log(&mut h, &[0xFF; 512]));
        assert!(!apply_nvme_log(&mut h, &log()[..511]));
        assert!(!h.has_report());
    }

    #[test]
    fn mapping_and_bus_replies() {
        let mut e = vec![0u8; 8 + 48];
        put32(&mut e, 0, 2);
        put32(&mut e, 8, 1);
        put32(&mut e, 32, 4);
        assert_eq!(parse_extents(&e), Some(vec![1, 4]));
        assert_eq!(parse_extents(&e[..40]), None);
        put32(&mut e, 0, u32::MAX);
        assert_eq!(parse_extents(&e), None);
        let mut n = vec![0u8; 12];
        put32(&mut n, 0, 7);
        put32(&mut n, 4, 3);
        assert_eq!(parse_device_number(&n), Some(3));
        put32(&mut n, 0, 2);
        assert_eq!(parse_device_number(&n), None, "not a disk");
        let mut d = vec![0u8; 32];
        for (code, bus) in [
            (11, DiskBus::Sata),
            (3, DiskBus::Sata),
            (7, DiskBus::Usb),
            (17, DiskBus::Nvme),
            (14, DiskBus::Virtual),
            (9, DiskBus::Network),
            (8, DiskBus::Other),
        ] {
            put32(&mut d, 28, code);
            assert_eq!(parse_bus(&d), Some(bus));
        }
        assert_eq!(parse_bus(&d[..31]), None);
    }

    #[test]
    fn temperature_reply_needs_the_composite_sensor() {
        let mut t = vec![0u8; 40];
        t[12] = 1;
        t[26..28].copy_from_slice(&38i16.to_le_bytes());
        assert_eq!(parse_temperature(&t), Some(38));
        t[26..28].copy_from_slice(&200i16.to_le_bytes());
        assert_eq!(parse_temperature(&t), None);
        t[12] = 0;
        assert_eq!(parse_temperature(&t), None);
        assert_eq!(parse_temperature(&t[..20]), None);
    }

    #[test]
    fn an_unproved_clear_prediction_is_not_good_but_a_warning_is_reported() {
        let mut r = vec![0u8; 516];
        assert_eq!(parse_prediction(&r), Some(false));
        assert_eq!(parse_prediction(&r[..515]), None);
        let mut h = blank_ata(1, DiskBus::Sata, Unavailable::NotSupported);
        apply_prediction(&mut h, false, PROVEN);
        assert_eq!(assess(&h).verdict, Verdict::NotAvailable);
        r[0] = 1;
        apply_prediction(&mut h, parse_prediction(&r).unwrap(), PROVEN);
        assert_eq!(assess(&h).verdict, Verdict::Failing);
        // After H1 proves the route, a clear flag may say "Good".
        let mut h = blank_ata(1, DiskBus::Sata, Unavailable::NotSupported);
        let proven = Proven {
            prediction_clear: true,
            ..PROVEN
        };
        apply_prediction(&mut h, false, proven);
        assert_eq!(assess(&h).verdict, Verdict::Good);
    }

    #[test]
    fn error_codes_become_reasons() {
        assert_eq!(failure(5), Unavailable::AccessRefused);
        assert_eq!(failure(21), Unavailable::Removed);
        assert_eq!(failure(1), Unavailable::NotSupported);
    }

    /// Run by hand to see what this machine reports (read only, no administrator rights):
    /// `cargo test --lib print_real_health -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_real_health() {
        use crate::core::contract::{HealthEvent, HealthService};
        let drives = crate::core::drives::list_drives().expect("drives");
        for e in crate::core::health::health_service().read(drives).iter() {
            println!("{e:#?}");
            if e == HealthEvent::Finished {
                break;
            }
        }
    }
}
