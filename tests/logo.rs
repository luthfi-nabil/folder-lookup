//! Acceptance test L8, automated part (F15, logo and icon set). The files are read as bytes;
//! no picture library is used.

use std::fs;
use std::path::{Path, PathBuf};

fn app(rel: &str) -> PathBuf {
    let mut p = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

fn bytes(rel: &str) -> Vec<u8> {
    fs::read(app(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn text(rel: &str) -> String {
    String::from_utf8(bytes(rel)).unwrap()
}

fn svgs() -> Vec<(String, String)> {
    let mut out: Vec<_> = fs::read_dir(app("design/logo"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".svg"))
        .map(|n| {
            let t = text(&format!("design/logo/{n}"));
            (n, t)
        })
        .collect();
    out.sort();
    out
}

/// `(width, height)` of an 8-bit RGBA PNG.
fn png_size(data: &[u8]) -> (u32, u32) {
    assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
    assert_eq!(&data[12..16], b"IHDR");
    assert_eq!((data[24], data[25]), (8, 6), "8-bit RGBA");
    let at = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap());
    (at(16), at(20))
}

/// `(size, image bytes)` of every picture in an ICO file.
fn ico() -> Vec<(u32, Vec<u8>)> {
    let d = bytes("design/logo/export/folder-lookup.ico");
    let u16_at = |i: usize| u16::from_le_bytes(d[i..i + 2].try_into().unwrap());
    let u32_at = |i: usize| u32::from_le_bytes(d[i..i + 4].try_into().unwrap()) as usize;
    assert_eq!((u16_at(0), u16_at(2)), (0, 1), "an icon file");
    (0..usize::from(u16_at(4)))
        .map(|i| {
            let e = 6 + i * 16;
            let side = |b: u8| if b == 0 { 256 } else { u32::from(b) };
            assert_eq!(side(d[e]), side(d[e + 1]), "square");
            let (len, at) = (u32_at(e + 8), u32_at(e + 12));
            (side(d[e]), d[at..at + len].to_vec())
        })
        .collect()
}

#[test]
fn ac_15_1_and_15_2_svg_files_hold_only_drawn_shapes_and_no_text() {
    let files = svgs();
    assert!(files.iter().any(|(n, _)| n == "logo.svg"), "one master");
    for (name, svg) in files {
        for bad in [
            "<text",
            "<tspan",
            "<image",
            "<font",
            "<use",
            "<script",
            "<foreignObject",
            "data:",
            "href",
            "base64",
            "@import",
            "url(",
        ] {
            assert!(!svg.contains(bad), "{name} holds {bad}");
        }
        assert_eq!(
            svg.matches("http").count(),
            svg.matches("http://www.w3.org/2000/svg").count(),
            "{name} links outside"
        );
    }
}

fn luminance(hex: u32) -> f64 {
    let part = |shift: u32| {
        let c = f64::from((hex >> shift) & 0xFF) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
}

fn contrast(a: u32, b: u32) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The fill of the folder shape.
fn main_fill(file: &str) -> u32 {
    let svg = text(&format!("design/logo/{file}"));
    let at = svg.find("id=\"folder\"").expect("a folder shape");
    let at = at + svg[at..].find("fill=\"#").expect("a fill") + 7;
    u32::from_str_radix(&svg[at..at + 6], 16).unwrap()
}

/// `name: hex(0x......)` values of the light (first) and dark (second) theme.
fn theme_colours(name: &str) -> (u32, u32) {
    let theme = text("src/ui/theme.rs");
    let found: Vec<u32> = theme
        .lines()
        .filter_map(|l| l.trim().strip_prefix(&format!("{name}: hex(0x")))
        .map(|v| u32::from_str_radix(&v[..6], 16).unwrap())
        .collect();
    assert_eq!(found.len(), 2, "{name} in both themes");
    (found[0], found[1])
}

#[test]
fn ac_15_3_variants_exist_and_stand_out_on_the_app_backgrounds() {
    for name in ["ground", "surface", "sunken"] {
        let (light, dark) = theme_colours(name);
        for file in ["logo.svg", "logo-mono.svg"] {
            let c = contrast(main_fill(file), light);
            assert!(c >= 3.0, "{file} on light {name}: {c:.2}");
        }
        for file in ["logo-dark.svg", "logo-mono-dark.svg"] {
            let c = contrast(main_fill(file), dark);
            assert!(c >= 3.0, "{file} on dark {name}: {c:.2}");
        }
    }
    // The app header, dark in both themes, shows the 20 px drawing.
    let (light, dark) = theme_colours("chrome");
    for bg in [light, dark] {
        let c = contrast(main_fill("logo-small-20.svg"), bg);
        assert!(c >= 3.0, "header mark: {c:.2}");
    }
}

#[test]
fn ac_15_4_small_sizes_have_their_own_drawings() {
    for (file, side) in [
        ("logo-small.svg", "16"),
        ("logo-small-20.svg", "20"),
        ("logo-small-24.svg", "24"),
    ] {
        let svg = text(&format!("design/logo/{file}"));
        assert!(
            svg.contains(&format!("viewBox=\"0 0 {side} {side}\"")),
            "{file} is drawn on a {side} px grid"
        );
    }
}

#[test]
fn ac_15_5_icon_and_png_sizes_with_transparency() {
    let images = ico();
    let mut sizes: Vec<u32> = images.iter().map(|i| i.0).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64, 128, 256]);
    for (side, data) in &images {
        if data.starts_with(b"\x89PNG") {
            assert_eq!(png_size(data), (*side, *side));
        } else {
            // A 32-bit bitmap: header, then BGRA rows.
            assert_eq!(u16::from_le_bytes([data[14], data[15]]), 32, "{side} px");
            let pixels = &data[40..40 + (*side * *side * 4) as usize];
            let alpha = |want: u8| pixels.chunks_exact(4).any(|p| p[3] == want);
            assert!(alpha(0) && alpha(255), "{side} px transparency");
        }
    }
    for side in [32, 64, 128, 256, 512] {
        let data = bytes(&format!("design/logo/export/logo-{side}.png"));
        assert_eq!(png_size(&data), (side, side));
    }
    let data = bytes("design/logo/export/logo-dark-256.png");
    assert_eq!(png_size(&data), (256, 256));
    let raw = bytes("design/logo/export/window-64.rgba");
    assert_eq!(raw.len(), 64 * 64 * 4);
    assert!(raw.chunks_exact(4).any(|p| p[3] == 0));
    assert!(raw.chunks_exact(4).any(|p| p[3] == 255));
}

#[cfg(all(windows, target_env = "gnu"))]
#[test]
fn ac_15_6_the_program_file_holds_every_icon_picture() {
    let exe = fs::read(env!("CARGO_BIN_EXE_folder-lookup")).unwrap();
    for (side, image) in ico() {
        // Look for the first bytes, then compare the whole picture.
        let found = exe
            .windows(64)
            .enumerate()
            .filter(|(_, w)| *w == &image[..64])
            .any(|(at, _)| exe.get(at..at + image.len()) == Some(&image[..]));
        assert!(found, "{side} px picture is not in the program");
    }
}

#[test]
fn ac_15_6_installer_window_and_documents() {
    let iss = text("scripts/installer.iss");
    assert!(iss
        .lines()
        .any(|l| l.trim() == r"SetupIconFile=..\design\logo\export\folder-lookup.ico"));
    assert!(iss.contains("UninstallDisplayIcon={app}\\{#AppExe}"));
    assert!(text("src/ui/mod.rs").contains("design/logo/export/window-64.rgba"));
}

/// AC-15.6 also asks for the mark in the README and the user guide (task L7).
#[test]
fn ac_15_6_the_mark_appears_in_the_readme_and_the_user_guide() {
    for doc in ["README.md", "../docs/user-guide.md"] {
        assert!(text(doc).contains("logo"), "{doc} does not show the mark");
    }
}

#[test]
fn ac_15_7_the_clearance_record_names_dates_tools_and_fonts() {
    let c = text("design/logo/CLEARANCE.md");
    for need in ["2026-12-", "AI Designer", "Pillow", "font", "WinDirStat"] {
        assert!(c.contains(need), "CLEARANCE.md lacks {need}");
    }
}

#[test]
fn ac_15_9_no_picture_is_loaded_from_disk_at_run_time() {
    let toml = text("Cargo.toml");
    let iced = toml.lines().find(|l| l.starts_with("iced =")).unwrap();
    assert!(!iced.contains("\"image\"") && !iced.contains("\"svg\""));
    let ui = text("src/ui/mod.rs");
    assert!(ui.contains("include_bytes!(\"../../design/logo/export/window-64.rgba\")"));
    assert!(!ui.contains("icon::from_file"));
}
