//! Timing of one real scan (T4). Ignored by default; run it alone, one scan per process, so that
//! the process CPU time can be read from outside:
//! `FL_PERF_PATH=D:\fl-test\t100k FL_PERF_KIND=full FL_PERF_MODE=performance cargo test --release --test perf_real -- --ignored --nocapture`
//! No history is saved (the scan service here has none), so nothing is written anywhere.
mod common;
use common::*;
use folder_lookup::core::contract::*;
use folder_lookup::core::modes::Limits;
use folder_lookup::platform;
use std::path::PathBuf;
use std::sync::Arc;

#[test]
#[ignore = "timing: needs FL_PERF_PATH"]
fn one_real_scan_timed() {
    let Some(path) = std::env::var_os("FL_PERF_PATH").map(PathBuf::from) else {
        return;
    };
    let kind = match std::env::var("FL_PERF_KIND").as_deref() {
        Ok("quick") => ScanKind::Quick,
        _ => ScanKind::Full,
    };
    let mode = match std::env::var("FL_PERF_MODE").as_deref() {
        Ok("normal") => ScanMode::Normal,
        _ => ScanMode::Performance,
    };
    let drive = platform::current().drive_kind(&path);
    let svc = service_with(
        Arc::new(PlatformReader),
        platform::current().protected_folders(),
        Limits::default(),
        drive,
    );
    let mut r = request(vec![path.clone()], kind, mode);
    r.options.system_root = platform::current().system_root();
    let t = std::time::Instant::now();
    let ev = collect(&svc.start(r).unwrap());
    let el = t.elapsed();
    let res = &results(&ev)[0];
    let s = &res.summary;
    let items = s.file_count + s.folder_count;
    println!(
        "PERF {kind:?} {mode:?} drive={drive:?}: {el:?}, {} files, {} folders, {} bytes, state {:?}, {:.0} items/s, tree memory {} MB, progress events {}",
        s.file_count,
        s.folder_count,
        s.total_size,
        s.state,
        items as f64 / el.as_secs_f64(),
        res.source.memory_bytes() / 1_048_576,
        ev.iter().filter(|e| matches!(e, ScanEvent::Progress(_))).count()
    );
}
