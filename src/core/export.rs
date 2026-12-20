//! CSV export (task B10, AC-9.1 to AC-9.6).
//!
//! * Scope: "what I see" writes the rows the list shows (the current search, sort, filter and
//!   open folders; a closed folder is one row, AC-9.1a). "Whole scan" writes every entry, in
//!   the order of the result (a folder before what is inside it), the scanned folder first.
//! * Columns (AC-9.2): Name, Type, Full path, Parent folder, Size (bytes), Allocated size
//!   (bytes), Item count, Modified, Approximate. Modified is local time, `YYYY-MM-DD HH:MM:SS`.
//! * File: UTF-8 with a byte order mark so Excel reads accents and non-Latin letters (AC-9.3),
//!   quoted per RFC 4180 (comma, semicolon, quote, CR and LF force quotes; quotes are doubled; lines end
//!   with CRLF).
//! * Formula guard (AC-9.4): a text cell that starts with `=`, `+`, `-` or `@` (and, as OWASP
//!   advises, a tab or carriage return) gets a leading apostrophe.
//! * Destination (AC-9.5): never inside a scanned folder, except on a whole-drive scan, where a
//!   location on that drive is allowed after a notice. The app's own data folder is always
//!   allowed. An existing file inside a scan, a link to one and a file with more than one name
//!   are never overwritten.
//! * Writing (AC-9.6, I6): the rows go to a hidden temporary file next to the destination, which
//!   is renamed over it when every row is written. A failed export removes the temporary file
//!   and leaves a previous file as it was. Nothing else is written.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::contract::{
    CancelFlag, CoreError, DestinationCheck, ExportReport, ExportRequest, ExportScope,
    ExportService, NodeInfo, NodeKind, ResultsSource,
};
use super::paths::{is_inside, normalize};
use crate::platform;
use crate::platform::localtime::with_offset;

/// The column titles, in order (AC-9.2).
pub const COLUMNS: [&str; 9] = [
    "Name",
    "Type",
    "Full path",
    "Parent folder",
    "Size (bytes)",
    "Allocated size (bytes)",
    "Item count",
    "Modified",
    "Approximate",
];

/// Rows fetched from the result at a time.
const CHUNK: usize = 5000;

const NOTICE: &str =
    "This location is on the drive you scanned. The new file will be added to that drive.";

/// One scanned start point, for the destination rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedRoot {
    pub path: PathBuf,
    /// The scan covered a whole drive (AC-9.5 exception).
    pub whole_drive: bool,
}

/// The real [`ExportService`]: writes the CSV of one result.
pub struct CsvExport {
    source: Arc<dyn ResultsSource>,
    scanned: Vec<ScannedRoot>,
    app_data: Option<PathBuf>,
    case_insensitive: bool,
    utc_offset: fn(i64) -> i32,
}

impl CsvExport {
    /// Export for `source`. The scanned folder and the whole-drive flag come from its summary;
    /// the app-data folder and the offset of the time zone from the platform.
    pub fn new(source: Arc<dyn ResultsSource>) -> Self {
        let summary = source.summary();
        let p = platform::current();
        Self {
            scanned: vec![ScannedRoot {
                path: summary.path,
                whole_drive: summary.whole_drive,
            }],
            source,
            app_data: p.app_dirs().map(|d| d.root),
            case_insensitive: p.paths_are_case_insensitive(),
            utc_offset: |t| platform::current().local_utc_offset(t),
        }
    }

    /// Another scanned start point (a queue of several scans): the file may not go there either.
    pub fn with_scanned_root(mut self, path: PathBuf, whole_drive: bool) -> Self {
        self.scanned.push(ScannedRoot { path, whole_drive });
        self
    }

    /// Replaces the always-allowed app-data folder (tests, or a portable build).
    pub fn with_app_data_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.app_data = dir;
        self
    }

    /// Replaces the time-zone offset used for the Modified column.
    pub fn with_utc_offset(mut self, f: fn(i64) -> i32) -> Self {
        self.utc_offset = f;
        self
    }

    /// Replaces the case rule of path comparison (tests).
    pub fn with_case_insensitive(mut self, yes: bool) -> Self {
        self.case_insensitive = yes;
        self
    }

    /// Is `destination` (as written, or where it really is after links) inside `folder`? Three
    /// ways to say yes: by path text, by the real location of the scanned folder, and by file
    /// identity, which also sees `\\localhost\D$\scan`, a `subst` drive or a mounted volume as
    /// the same folder (B2).
    fn inside(&self, destination: &Path, real: &Path, folder: &Path) -> bool {
        let ci = self.case_insensitive;
        if is_inside(destination, folder, ci) || is_inside(real, folder, ci) {
            return true;
        }
        // The scanned folder itself may be reached through a link.
        if fs::canonicalize(folder).is_ok_and(|f| is_inside(real, &f, ci)) {
            return true;
        }
        let p = platform::current();
        match p.file_identity(folder) {
            Some(id) => real.ancestors().any(|a| p.file_identity(a) == Some(id)),
            None => false,
        }
    }

    fn write_rows(
        &self,
        scope: ExportScope,
        request: &ExportRequest,
        out: &mut impl Write,
    ) -> Result<u64, CoreError> {
        let io = |e: std::io::Error| CoreError::Io(format!("Could not write the file: {e}"));
        let approximate = if self.source.summary().approximate {
            "yes"
        } else {
            "no"
        };
        out.write_all(b"\xEF\xBB\xBF").map_err(io)?;
        out.write_all(header_line().as_bytes()).map_err(io)?;
        let mut count = 0u64;
        let mut line = String::new();
        let mut emit = |info: &NodeInfo, out: &mut dyn Write| -> Result<(), CoreError> {
            let path = self.source.full_path(info.id).unwrap_or_default();
            line.clear();
            self.row_line(&mut line, info, &path, approximate);
            out.write_all(line.as_bytes()).map_err(io)?;
            count += 1;
            Ok(())
        };
        match scope {
            ExportScope::WholeScan => {
                // Ids run from 0 without gaps; the first id that does not exist ends the loop.
                let mut id = 0;
                while let Some(info) = self.source.node(id) {
                    emit(&info, out)?;
                    id += 1;
                }
            }
            ExportScope::WhatISee => {
                let view = self.source.query(&request.query, &CancelFlag::new())?;
                let mut start = 0;
                while start < view.len() {
                    let rows = self.source.rows(&view, start..start + CHUNK);
                    if rows.is_empty() {
                        break;
                    }
                    for row in &rows {
                        emit(&row.info, out)?;
                    }
                    start += CHUNK;
                }
            }
        }
        out.flush().map_err(io)?;
        Ok(count)
    }

    fn row_line(&self, line: &mut String, info: &NodeInfo, path: &str, approximate: &str) {
        let parent = Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = match info.kind {
            NodeKind::Folder => "Folder",
            NodeKind::File => "File",
            NodeKind::Link => "Link",
        };
        let modified = info
            .modified
            .map(|t| with_offset(t, (self.utc_offset)(t)).long())
            .unwrap_or_default();
        push_text(line, &info.name);
        line.push(',');
        push_text(line, kind);
        line.push(',');
        push_text(line, path);
        line.push(',');
        push_text(line, &parent);
        line.push_str(&format!(
            ",{},{},{},",
            info.size, info.allocated, info.item_count
        ));
        push_text(line, &modified);
        line.push(',');
        push_text(line, approximate);
        line.push_str("\r\n");
    }
}

impl ExportService for CsvExport {
    fn check_destination(&self, destination: &Path) -> Result<DestinationCheck, CoreError> {
        if destination.file_name().is_none() || destination.is_dir() {
            return Err(CoreError::InvalidInput(
                "Choose a file name for the export.".into(),
            ));
        }
        if !destination.is_absolute() {
            return Err(CoreError::InvalidInput(format!(
                "Choose a full location: {}",
                destination.display()
            )));
        }
        let folder = destination.parent().unwrap_or(destination);
        let real_folder = fs::canonicalize(folder).map_err(|e| match e.kind() {
            ErrorKind::NotFound => CoreError::PathNotFound(folder.to_path_buf()),
            _ => CoreError::NotReadable(folder.to_path_buf()),
        })?;
        if !real_folder.is_dir() {
            return Err(CoreError::PathNotFound(folder.to_path_buf()));
        }
        // Where the file would really land, after junctions and links. An existing file is
        // resolved too: a symbolic link to a scanned file lands on that file.
        let name = destination.file_name().unwrap_or_default();
        let exists = fs::symlink_metadata(destination).is_ok();
        let real = if exists {
            fs::canonicalize(destination).map_err(|_| {
                CoreError::InvalidInput(format!(
                    "{} cannot be checked. Choose another file name.",
                    destination.display()
                ))
            })?
        } else {
            real_folder.join(name)
        };
        let real = normalize(&real);
        let destination = normalize(destination);

        // A file with more than one name may be a scanned file under another name: writing it
        // would change the scanned file. Choose another name (B2).
        if exists && platform::current().link_count(&real).is_none_or(|n| n > 1) {
            return Err(CoreError::InvalidInput(format!(
                "{} has more than one name (a hard link) and may be one of the scanned files. \
                 Choose another file name.",
                destination.display()
            )));
        }

        // The app's own folder is always allowed (AC-9.5).
        if let Some(app) = &self.app_data {
            if self.inside(&destination, &real, app) {
                return Ok(DestinationCheck::Allowed);
            }
        }
        let mut notice = false;
        for root in &self.scanned {
            // A scanned folder that exists but cannot be resolved cannot be ruled out.
            if let Err(e) = fs::metadata(&root.path) {
                if e.kind() != ErrorKind::NotFound {
                    return Err(CoreError::NotReadable(root.path.clone()));
                }
            }
            if self.inside(&destination, &real, &root.path) {
                // A new file on a scanned drive is allowed after a notice; an existing file
                // inside any scan is never overwritten, it may be one that was scanned.
                if root.whole_drive && !exists {
                    notice = true;
                } else {
                    return Err(CoreError::InsideScannedFolder(destination));
                }
            }
        }
        Ok(if notice {
            DestinationCheck::AllowedAfterNotice(NOTICE.into())
        } else {
            DestinationCheck::Allowed
        })
    }

    fn export(&self, request: &ExportRequest) -> Result<ExportReport, CoreError> {
        // The same check again, so a caller that skipped it still cannot write inside a scan.
        self.check_destination(&request.destination)?;
        // The rows go to a new file next to the destination. Only when every row is written is
        // it renamed over the destination, which replaces the old file (or a link to a scanned
        // file, never what the link points to). A failed export leaves the old file as it was
        // (I6) and no temporary file behind (AC-9.6).
        let temp = temp_name(&request.destination);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| {
                CoreError::Io(format!(
                    "Could not create {}: {e}",
                    request.destination.display()
                ))
            })?;
        let mut out = BufWriter::with_capacity(256 * 1024, file);
        let written = self
            .write_rows(request.scope, request, &mut out)
            .and_then(|rows| {
                let file: File = out
                    .into_inner()
                    .map_err(|e| CoreError::Io(format!("Could not write the file: {e}")))?;
                file.sync_all()
                    .map_err(|e| CoreError::Io(format!("Could not write the file: {e}")))?;
                drop(file);
                fs::rename(&temp, &request.destination).map_err(|e| {
                    CoreError::Io(format!(
                        "Could not save {}: {e}",
                        request.destination.display()
                    ))
                })?;
                Ok(rows)
            });
        match written {
            Ok(rows) => Ok(ExportReport {
                path: request.destination.clone(),
                rows,
            }),
            Err(e) => {
                let _ = fs::remove_file(&temp);
                Err(e)
            }
        }
    }
}

/// Name of the temporary file next to `destination`: short and fixed in form, so it never
/// outgrows the name limit when the destination name is long (N5) and never carries a `:` that
/// would address a stream of another file (N6). Unique for this process and moment.
fn temp_name(destination: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        ".folder-lookup-{}-{}.part",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    );
    destination.with_file_name(name)
}

fn header_line() -> String {
    let mut s = String::new();
    for (i, c) in COLUMNS.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        push_field(&mut s, c);
    }
    s.push_str("\r\n");
    s
}

/// Appends a text cell: formula guard first (AC-9.4), then RFC 4180 quoting (AC-9.3).
fn push_text(out: &mut String, text: &str) {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        let mut guarded = String::with_capacity(text.len() + 1);
        guarded.push('\'');
        guarded.push_str(text);
        push_field(out, &guarded);
    } else {
        push_field(out, text);
    }
}

/// Appends one field, in quotes when it holds a comma, quote, CR or LF.
fn push_field(out: &mut String, text: &str) {
    if text.contains([',', ';', '"', '\r', '\n']) {
        out.push('"');
        for c in text.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
    } else {
        out.push_str(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::contract::{QueryRequest, ScanKind, ScanMode, SortDirection, SortKey};
    use crate::core::source::TreeSource;
    use crate::core::tree::{FinishInfo, NewEntry, ScanTree};
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::time::Duration;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fl-export-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        normalize(&fs::canonicalize(&d).unwrap())
    }

    /// Root `base/scan`: `a,b.txt` (10), `=SUM(A1).txt` (5), `Ünï "q".txt` (7),
    /// `docs` (folder) with `-note.md` (3), and a link `lnk`.
    fn source(base: &Path, whole_drive: bool, kind: ScanKind) -> Arc<TreeSource> {
        let root = base.join("scan");
        let mut t = ScanTree::new(root, kind, ScanMode::Normal, whole_drive, Some(0), 8);
        let r = t
            .add_children(
                0,
                &[
                    NewEntry::file(OsStr::new("a,b.txt"), 10, 4096, Some(86_400)),
                    NewEntry::file(OsStr::new("=SUM(A1).txt"), 5, 4096, None),
                    NewEntry::file(OsStr::new("Ünï \"q\".txt"), 7, 4096, Some(0)),
                    NewEntry::folder(OsStr::new("docs"), Some(60)),
                    NewEntry::link(OsStr::new("lnk"), Some(PathBuf::from("/x")), None),
                ],
            )
            .unwrap();
        t.add_children(
            r.start + 3,
            &[NewEntry::file(OsStr::new("-note.md"), 3, 4096, Some(1))],
        )
        .unwrap();
        t.finish(FinishInfo::complete(Duration::from_secs(1)));
        Arc::new(TreeSource::new(t))
    }

    fn exporter(src: &Arc<TreeSource>) -> CsvExport {
        CsvExport::new(src.clone())
            .with_app_data_dir(None)
            .with_utc_offset(|_| 7 * 3600)
            .with_case_insensitive(false)
    }

    fn request(dest: PathBuf, scope: ExportScope, q: QueryRequest) -> ExportRequest {
        ExportRequest {
            scope,
            destination: dest,
            query: q,
        }
    }

    fn read(p: &Path) -> Vec<u8> {
        fs::read(p).unwrap()
    }

    #[test]
    fn temp_name_is_short_and_has_no_colon_whatever_the_destination() {
        // N5, N6: a 249-character name or `x.txt:y.csv` must not shape the temporary name.
        let long = PathBuf::from("out").join(format!("{}.csv", "a".repeat(245)));
        let t = temp_name(&long);
        assert!(t.file_name().unwrap().len() < 60);
        assert_eq!(t.parent(), long.parent());
        let ads = temp_name(Path::new("out/x.txt:y.csv"));
        assert!(!ads.file_name().unwrap().to_string_lossy().contains(':'));
        assert_ne!(temp_name(&long), temp_name(&long));
    }

    #[test]
    fn quoting_follows_rfc_4180() {
        let mut s = String::new();
        push_field(&mut s, "plain");
        s.push('|');
        push_field(&mut s, "a,b");
        s.push('|');
        push_field(&mut s, "say \"hi\"");
        s.push('|');
        push_field(&mut s, "two\nlines");
        s.push('|');
        push_field(&mut s, "cr\rhere");
        assert_eq!(
            s,
            "plain|\"a,b\"|\"say \"\"hi\"\"\"|\"two\nlines\"|\"cr\rhere\""
        );
    }

    #[test]
    fn formula_guard_adds_an_apostrophe() {
        for (input, want) in [
            ("=1+1", "'=1+1"),
            ("+1", "'+1"),
            ("-1", "'-1"),
            ("@SUM(A1)", "'@SUM(A1)"),
            ("\tx", "'\tx"),
            ("normal", "normal"),
            ("a=b", "a=b"),
            ("", ""),
        ] {
            let mut s = String::new();
            push_text(&mut s, input);
            assert_eq!(s, want, "{input:?}");
        }
        // The apostrophe comes first, then the quoting.
        let mut s = String::new();
        push_text(&mut s, "=A,B");
        assert_eq!(s, "\"'=A,B\"");
    }

    #[test]
    fn whole_scan_writes_bom_header_and_every_entry() {
        let d = temp_dir("whole");
        let src = source(&d, false, ScanKind::Full);
        let out = d.join("out").join("scan.csv");
        fs::create_dir(out.parent().unwrap()).unwrap();
        let rep = exporter(&src)
            .export(&request(
                out.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap();
        assert_eq!(rep.rows, 7); // root + 5 + 1 inside docs
        assert_eq!(rep.path, out);
        let bytes = read(&out);
        assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(
            lines[0],
            "Name,Type,Full path,Parent folder,Size (bytes),Allocated size (bytes),Item count,Modified,Approximate"
        );
        assert_eq!(lines.len(), 9); // header + 7 rows + the empty piece after the last CRLF
        assert_eq!(lines[8], "");
        let scan = d.join("scan");
        let root = scan.to_string_lossy();
        // Root: folder, size 25 (10+5+7+3), 6 items below, local time 1970-01-01 07:00:00.
        assert!(
            lines[1].starts_with(&format!("{root},Folder,{root},")),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains(",25,"), "{}", lines[1]);
        // A name with a comma is quoted; with quotes it is doubled.
        assert!(lines.iter().any(|l| l.starts_with("\"a,b.txt\",File,")));
        assert!(lines
            .iter()
            .any(|l| l.starts_with("\"Ünï \"\"q\"\".txt\",File,")));
        // Formula guard on names and paths.
        assert!(lines.iter().any(|l| l.starts_with("'=SUM(A1).txt,File,")));
        assert!(lines.iter().any(|l| l.starts_with("'-note.md,File,")));
        // Date in local time (offset +7 h): day two of 1970 for 86,400 s.
        let a = lines.iter().find(|l| l.starts_with("\"a,b.txt\"")).unwrap();
        assert!(a.contains("1970-01-02 07:00:00"), "{a}");
        // Size, allocated, items and the approximate flag.
        assert!(a.ends_with(",10,4096,0,1970-01-02 07:00:00,no"), "{a}");
        // Unknown date is empty; link has type Link.
        let eq = lines.iter().find(|l| l.contains("SUM")).unwrap();
        assert!(eq.ends_with(",5,4096,0,,no"), "{eq}");
        assert!(lines.iter().any(|l| l.starts_with("lnk,Link,")));
        // Parent folder of a nested file is the folder.
        let note = lines.iter().find(|l| l.contains("note.md")).unwrap();
        assert!(
            note.contains(&format!(",{},3,", scan.join("docs").to_string_lossy())),
            "{note}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn what_i_see_exports_the_visible_rows_only() {
        let d = temp_dir("see");
        let src = source(&d, false, ScanKind::Quick);
        let ex = exporter(&src);
        let out = d.join("see.csv");

        // Tree mode, docs closed: one row per top-level entry, nothing inside docs.
        let mut q = QueryRequest::new(0);
        q.sort = SortKey::Size;
        q.direction = SortDirection::Descending;
        let rep = ex
            .export(&request(out.clone(), ExportScope::WhatISee, q.clone()))
            .unwrap();
        assert_eq!(rep.rows, 5);
        let text = String::from_utf8(read(&out)[3..].to_vec()).unwrap();
        assert!(!text.contains("note.md"));
        assert!(text.lines().nth(1).unwrap().starts_with("\"a,b.txt\""));
        // Quick scan: every row says approximate.
        assert!(text.lines().skip(1).all(|l| l.ends_with(",yes")));

        // Open the folder: its content appears.
        let docs = (1..8)
            .find(|&i| src.node(i).is_some_and(|n| n.name == "docs"))
            .unwrap();
        q.expanded = HashSet::from([docs]);
        let rep = ex
            .export(&request(out.clone(), ExportScope::WhatISee, q.clone()))
            .unwrap();
        assert_eq!(rep.rows, 6);

        // Search + filter: only the matches, as a flat list in the chosen sort.
        let mut q = QueryRequest::new(0);
        q.search = ".txt".into();
        q.size.min = Some(6);
        let rep = ex
            .export(&request(out.clone(), ExportScope::WhatISee, q))
            .unwrap();
        assert_eq!(rep.rows, 2);
        let text = String::from_utf8(read(&out)[3..].to_vec()).unwrap();
        let rows: Vec<&str> = text.lines().skip(1).collect();
        assert!(
            rows[0].starts_with("\"a,b.txt\"") && rows[1].starts_with("\"Ünï"),
            "{rows:?}"
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn large_export_streams_in_chunks() {
        use crate::core::fake::{FakeOptions, FakeTree};
        let d = temp_dir("large");
        let tree = Arc::new(FakeTree::generate(&FakeOptions {
            entries: 20_000,
            root_path: d.join("scan"),
            ..FakeOptions::default()
        }));
        let ex = CsvExport::new(tree).with_app_data_dir(None);
        let out = d.join("big.csv");
        let rep = ex
            .export(&request(
                out.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap();
        assert_eq!(rep.rows, 20_000);
        let text = String::from_utf8(read(&out)[3..].to_vec()).unwrap();
        // Names never hold line breaks, so the count of lines is rows + header.
        assert_eq!(text.matches("\r\n").count(), 20_001);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn destination_inside_a_scanned_folder_is_refused() {
        let d = temp_dir("inside");
        let src = source(&d, false, ScanKind::Full);
        fs::create_dir_all(d.join("scan").join("docs")).unwrap();
        let ex = exporter(&src);
        for p in [
            d.join("scan").join("out.csv"),
            d.join("scan").join("docs").join("out.csv"),
        ] {
            let e = ex.check_destination(&p).unwrap_err();
            assert!(matches!(e, CoreError::InsideScannedFolder(_)), "{p:?}");
            // And export refuses to write it.
            let err = ex
                .export(&request(
                    p.clone(),
                    ExportScope::WholeScan,
                    QueryRequest::new(0),
                ))
                .unwrap_err();
            assert!(matches!(err, CoreError::InsideScannedFolder(_)));
            assert!(!p.exists());
        }
        // A sibling whose name starts the same is not inside.
        fs::create_dir_all(d.join("scan2")).unwrap();
        assert_eq!(
            ex.check_destination(&d.join("scan2").join("out.csv"))
                .unwrap(),
            DestinationCheck::Allowed
        );
        assert_eq!(
            ex.check_destination(&d.join("elsewhere.csv")).unwrap(),
            DestinationCheck::Allowed
        );
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn case_rule_applies_on_case_insensitive_systems() {
        let d = temp_dir("case");
        let src = source(&d, false, ScanKind::Full);
        fs::create_dir_all(d.join("scan")).unwrap();
        let upper = d.join("SCAN").join("x.csv");
        let ex = exporter(&src).with_case_insensitive(true);
        // On a case-sensitive disk `SCAN` does not exist and the parent check fails first, so
        // test the pure rule instead of the disk.
        assert!(ex.inside(&upper, &upper, &d.join("scan")));
        // Where the disk itself ignores case, `SCAN` really is the scanned folder, and the
        // identity check says so whatever the rule: only a case-sensitive disk can answer no.
        let ex = exporter(&src).with_case_insensitive(false);
        if !upper.parent().is_some_and(Path::exists) {
            assert!(!ex.inside(&upper, &upper, &d.join("scan")));
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn whole_drive_scan_allows_the_drive_after_a_notice_but_not_other_scans() {
        let d = temp_dir("drive");
        let src = source(&d, true, ScanKind::Full);
        fs::create_dir_all(d.join("scan")).unwrap();
        let ex = exporter(&src);
        match ex.check_destination(&d.join("scan").join("x.csv")).unwrap() {
            DestinationCheck::AllowedAfterNotice(text) => assert!(text.contains("drive")),
            other => panic!("{other:?}"),
        }
        // A second scan of a plain folder that holds the target still refuses.
        let ex = exporter(&src).with_scanned_root(d.join("scan"), false);
        assert!(matches!(
            ex.check_destination(&d.join("scan").join("x.csv")),
            Err(CoreError::InsideScannedFolder(_))
        ));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn app_data_folder_is_always_allowed() {
        let d = temp_dir("appdata");
        // Whole-drive scan on a root that holds the app folder, and a plain scan around it.
        let src = source(&d, false, ScanKind::Full);
        let app = d.join("scan").join("FolderLookup");
        fs::create_dir_all(&app).unwrap();
        let ex = exporter(&src).with_app_data_dir(Some(app.clone()));
        assert_eq!(
            ex.check_destination(&app.join("export.csv")).unwrap(),
            DestinationCheck::Allowed
        );
        // The rest of the scanned folder is still refused.
        assert!(ex.check_destination(&d.join("scan").join("x.csv")).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_destinations_are_refused_without_writing() {
        let d = temp_dir("bad");
        let src = source(&d, false, ScanKind::Full);
        let ex = exporter(&src);
        // Folder that does not exist.
        assert!(matches!(
            ex.check_destination(&d.join("nope").join("x.csv")),
            Err(CoreError::PathNotFound(_))
        ));
        // A folder instead of a file.
        fs::create_dir(d.join("folder.csv")).unwrap();
        assert!(matches!(
            ex.check_destination(&d.join("folder.csv")),
            Err(CoreError::InvalidInput(_))
        ));
        // A relative location.
        assert!(matches!(
            ex.check_destination(Path::new("x.csv")),
            Err(CoreError::InvalidInput(_))
        ));
        assert!(!d.join("nope").exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn only_the_chosen_file_is_written_and_scanned_files_are_untouched() {
        let d = temp_dir("only");
        let src = source(&d, false, ScanKind::Full);
        let out_dir = d.join("out");
        fs::create_dir(&out_dir).unwrap();
        let out = out_dir.join("x.csv");
        exporter(&src)
            .export(&request(
                out.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap();
        let names: Vec<_> = fs::read_dir(&out_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("x.csv")]);
        assert!(!d.join("scan").exists()); // the "scan" folder was only data in the tree
                                           // Exporting again over an existing file replaces it.
        let first = read(&out);
        exporter(&src)
            .export(&request(
                out.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap();
        assert_eq!(read(&out).len(), first.len());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_query_leaves_no_file_behind() {
        let d = temp_dir("fail");
        let src = source(&d, false, ScanKind::Full);
        let out = d.join("x.csv");
        let q = QueryRequest::new(9999); // unknown root
        let err = exporter(&src)
            .export(&request(out.clone(), ExportScope::WhatISee, q))
            .unwrap_err();
        assert!(matches!(err, CoreError::UnknownNode(9999)));
        assert!(!out.exists());
        let _ = fs::remove_dir_all(&d);
    }

    fn real_scan_folder(d: &Path) -> PathBuf {
        let scan = d.join("scan");
        fs::create_dir_all(scan.join("docs")).unwrap();
        fs::write(scan.join("f.txt"), vec![b'x'; 1000]).unwrap();
        scan
    }

    #[test]
    fn a_failed_export_keeps_the_previous_file_and_leaves_nothing_behind() {
        // I6: the old report is not destroyed by an export that fails after it started.
        let d = temp_dir("keep");
        let src = source(&d, false, ScanKind::Full);
        let out = d.join("report.csv");
        fs::write(&out, b"previous report").unwrap();
        let err = exporter(&src)
            .export(&request(
                out.clone(),
                ExportScope::WhatISee,
                QueryRequest::new(9999),
            ))
            .unwrap_err();
        assert!(matches!(err, CoreError::UnknownNode(9999)));
        assert_eq!(read(&out), b"previous report");
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["report.csv"], "no temporary file may stay");
        // A good export replaces it completely.
        exporter(&src)
            .export(&request(
                out.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap();
        assert_eq!(&read(&out)[..3], b"\xEF\xBB\xBF");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hard_link_to_a_scanned_file_is_never_overwritten() {
        // B2: `out\report.csv` is another name of the scanned `scan\f.txt`.
        let d = temp_dir("hardlink");
        let src = source(&d, false, ScanKind::Full);
        let scan = real_scan_folder(&d);
        fs::create_dir(d.join("out")).unwrap();
        let link = d.join("out").join("report.csv");
        if fs::hard_link(scan.join("f.txt"), &link).is_err() {
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let ex = exporter(&src);
        assert!(ex.check_destination(&link).is_err());
        let err = ex
            .export(&request(
                link.clone(),
                ExportScope::WholeScan,
                QueryRequest::new(0),
            ))
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidInput(_)), "{err:?}");
        assert_eq!(fs::read(scan.join("f.txt")).unwrap().len(), 1000);
        assert_eq!(fs::read(&link).unwrap().len(), 1000);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_symbolic_link_to_a_scanned_file_is_refused() {
        // B2, symbolic link flavour (where the platform lets the test make one).
        let d = temp_dir("symlink");
        let src = source(&d, false, ScanKind::Full);
        let scan = real_scan_folder(&d);
        fs::create_dir(d.join("out")).unwrap();
        let link = d.join("out").join("report.csv");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(scan.join("f.txt"), &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(scan.join("f.txt"), &link).is_ok();
        if made {
            let ex = exporter(&src);
            assert!(matches!(
                ex.check_destination(&link),
                Err(CoreError::InsideScannedFolder(_))
            ));
            assert!(ex
                .export(&request(
                    link.clone(),
                    ExportScope::WholeScan,
                    QueryRequest::new(0),
                ))
                .is_err());
            assert_eq!(fs::read(scan.join("f.txt")).unwrap().len(), 1000);
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn an_existing_file_inside_a_whole_drive_scan_is_not_overwritten() {
        // B2: the notice rule is for new files; a file that is already there may be scanned.
        let d = temp_dir("existing");
        let src = source(&d, true, ScanKind::Full);
        let scan = real_scan_folder(&d);
        let ex = exporter(&src);
        assert!(matches!(
            ex.check_destination(&scan.join("new.csv")).unwrap(),
            DestinationCheck::AllowedAfterNotice(_)
        ));
        assert!(matches!(
            ex.check_destination(&scan.join("f.txt")),
            Err(CoreError::InsideScannedFolder(_))
        ));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_link_to_the_scanned_folder_does_not_hide_it() {
        // B2: the destination reaches the scanned folder through a junction or link.
        use crate::core::testutil::{dir_link, LinkGuard};
        let d = temp_dir("alias");
        let src = source(&d, false, ScanKind::Full);
        let scan = real_scan_folder(&d);
        let elsewhere = d.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let alias = elsewhere.join("alias");
        if dir_link(&alias, &scan) {
            let _links = LinkGuard(vec![alias.clone()]);
            assert!(matches!(
                exporter(&src).check_destination(&alias.join("x.csv")),
                Err(CoreError::InsideScannedFolder(_))
            ));
            assert!(matches!(
                exporter(&src).check_destination(&alias.join("docs").join("x.csv")),
                Err(CoreError::InsideScannedFolder(_))
            ));
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn the_local_share_name_of_the_scanned_folder_is_recognised() {
        // B2: `\\localhost\D$\...` is the same folder as `D:\...`. Needs the administrative
        // share, which exists only for administrators: skipped otherwise.
        let d = temp_dir("unc");
        let src = source(&d, false, ScanKind::Full);
        real_scan_folder(&d);
        let text = d.to_string_lossy().into_owned();
        let Some((drive, rest)) = text.split_once(":\\") else {
            return;
        };
        let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}\scan"));
        if fs::metadata(&share).is_ok() {
            assert!(matches!(
                exporter(&src).check_destination(&share.join("x.csv")),
                Err(CoreError::InsideScannedFolder(_))
            ));
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn semicolons_are_quoted() {
        let mut s = String::new();
        push_text(&mut s, "x;=1+1.txt");
        assert_eq!(s, "\"x;=1+1.txt\"");
    }
}
