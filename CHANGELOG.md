# Changelog

All notable changes to Folder Lookup are recorded here.
Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versioning: [SemVer](https://semver.org/).

## [0.1.0] - 2026-12-20

First version. Windows 11 x64 is built and tested; macOS and Linux code is prepared but not run.

### Added
- Scanning: drive picker, folder picker and pasted path; queue of several scans; quick scan (approximate, metadata walk, no administrator prompt) and full scan (exact, hard links counted once).
- Performance mode and normal mode with SSD/HDD detection; normal mode stops full scans at 500,000 items per queue item (notice at 200,000); memory warning at 2 GB and clean stop at 4 GB.
- Scope rules: Windows folder, `$Recycle.Bin` and `System Volume Information` never scanned; cloud folders skipped unless chosen; links listed and not followed; loop guard; long paths kept; vanished files ignored.
- Results tree with size, percent of parent, item count, date and location; search, sort and size filter (flat list while searching or filtering).
- Show in file manager (Explorer on Windows, `open -R` on macOS, `xdg-open` on Linux). Scanned files are never opened.
- CSV export (UTF-8 with BOM, RFC 4180, formula guard) with "What I see" and "Whole scan"; refuses a location inside the scanned folder.
- History of the 3 newest complete full scans per path, and a compare screen.
- Settings in `%APPDATA%\FolderLookup\` (mode, size filter, start path, window size, theme).
- Light and dark theme, "Cancel this scan" and "Cancel all", partial/approximate/skipped badges and banners, disconnected-drive alert.
- Platform layer for Windows, macOS and Linux; test-tree scripts (`make-test-tree.ps1`, `.sh`); `package.ps1` and `installer.iss` (portable zip and per-user installer).
- README, user guide and release notes.

### Changed
- Quick scan decision: metadata walk first; the administrator / file-table route (AC-2.1, AC-2.2) is deferred to 1.1.
- Developer demo switch no longer writes any file; its report goes to stderr.

### Fixed (from review and acceptance test)
- Junction or link to the system drive could reach the Windows folder; now blocked.
- CSV export could overwrite a scanned file through a symlink, hard link, `\\localhost\X$` path or short name; destination check now resolves these.
- Export writes through a temp file and rename, so a failed export keeps the earlier file.
- Queue and search-index memory now count toward the 4 GB cap.
- Drive listing no longer pops up "no disk" dialogs or touches CD and empty removable drives.
- Slow path and drive checks moved off the UI thread.
- First query after a large scan is faster (sort orders prepared in the background).
- Protected folders on Linux and macOS read from the mount table.
- `package.ps1` stops when licence texts are missing unless `-AllowMissingLicences` is given.
- Speed tests no longer write to the real history folder.

### Known limits
- Quick scan is not faster than full scan on the tested PC, and overcounts hard links (about 0.5%).
- 20 third-party libraries have no licence text in the package; add them before shipping.
- Installer not yet run through install and uninstall; it is unsigned (SmartScreen may warn).
- Not verified: real HDD, USB unplug, OneDrive/Google Drive, network drives, Excel, Windows 10, macOS and Linux runs. See `docs\release-notes.md`.
