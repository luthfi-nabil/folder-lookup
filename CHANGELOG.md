# Changelog

All notable changes to Folder Lookup are recorded here.
Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versioning: [SemVer](https://semver.org/).

## [0.1.1] - 2026-12-24

Release candidate. Reviewed on 2026-12-23: merge-ready for Windows, no blocking findings. Not packaged and not handed out.

### Added
- Drive cards show the remaining life under the drive size ("Life left: 97%", 100% minus wear, never below 0%). No line when the wear is unknown or does not apply.
- Disk health (read only) on Windows: one word per drive card ("Good", "Caution", "Failing", "Checking...", "Not available") with its reason; "Health details" view (verdict and reason, SMART status, temperature, power-on hours, SSD wear, reallocated sectors, reading time; NVMe spare capacity and media errors); "Refresh health". Read once when the drive list loads and on request; a drive that does not answer within 5 seconds shows "Not available". Network, cloud and optical drives are not queried. Serial numbers are not read. Readings are kept in memory only.
- "Run as administrator" button, shown only when the app is not elevated and a drive says "needs administrator". It opens the Windows permission prompt; the app restarts only if the user accepts, keeps the start screen, and starts no scan by itself.
- Original Folder Lookup logo and icon set (`app\design\logo\`): window icon, taskbar, `folder-lookup.exe` icon, installer icon, and the mark in the app header.

### Changed
- README and user guide show the logo and describe disk health and the administrator button.
- Timing tests in `core\health.rs` and `core\scan_full.rs` no longer depend on short sleeps (test code only).
- A sector count above 65,535 (SATA attributes 5, 197, 198) shows "Not available" and never causes "Caution" or "Good" (AC-14.22).
- NVMe warning bits 6 and 7 do not change the verdict. A "Good" drive with one of them set says "Unknown warning flag, no known problem", never "no warnings" (AC-14.23).
- The program carries version details (file and product version 0.1.1) in its Windows resource (Tester D-3).
- Developer-reported fixes for Reviewer minor findings M2 to M6 (restart messages, start points, demo mode, NVMe log check). Not yet re-checked by the Reviewer or the Tester.

### Fixed
- AC-15.6: the README and user guide show the logo (Tester D-1).

### Not verified in 0.1.1
- SATA and USB drives (no real hardware tested).
- The Windows permission prompt, the restart, and the elevated health reading (not run).
- The icon on screen in the window, taskbar, Explorer, installer, shortcuts and installed-apps list (not checked).
- macOS: not run, and its `cargo check` not run.
- Packaging: `package.ps1` and the installer have not been run for 0.1.1.
- The MSVC toolchain build gets no program icon (Tester D-3, open). Version details are added.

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
