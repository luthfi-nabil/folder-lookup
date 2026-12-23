//! Settings (task B12): one small JSON file in the app's own data folder (AC-12.1, AC-12.2).
//!
//! Remembered: scan mode, the last size filter, the last start path, the window size and the
//! theme choice. The file lives in the platform's app-data folder
//! (`%APPDATA%\FolderLookup\settings.json` on Windows), never in a scanned folder. A file that
//! cannot be read as settings is ignored and replaced with defaults. A single bad value falls
//! back to its default and the file is rewritten clean.
//!
//! No JSON crate: the file is tiny and flat, so a small strict reader and writer is here.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::contract::{CoreError, ScanMode, SizeFilter, SizeUnit};
use crate::platform;

/// Settings files bigger than this are not settings (AC-12.2: small).
const MAX_FILE_BYTES: u64 = 64 * 1024;
/// Longest text kept for a filter box.
const MAX_FILTER_TEXT: usize = 32;
/// Window sizes outside this range are ignored.
pub(crate) const WINDOW_RANGE: std::ops::RangeInclusive<u32> = 320..=16_384;

/// Theme choice (AC-12.3). `System` follows the operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// The size filter as the user typed it, so the boxes come back exactly (AC-7.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSizeFilter {
    pub min_text: String,
    pub min_unit: SizeUnit,
    pub max_text: String,
    pub max_unit: SizeUnit,
}

impl Default for SavedSizeFilter {
    fn default() -> Self {
        Self {
            min_text: String::new(),
            min_unit: SizeUnit::MB,
            max_text: String::new(),
            max_unit: SizeUnit::MB,
        }
    }
}

impl SavedSizeFilter {
    /// The filter these texts stand for (`Err` if they are not valid).
    pub fn filter(&self) -> Result<SizeFilter, CoreError> {
        Ok(SizeFilter::parse(
            &self.min_text,
            self.min_unit,
            &self.max_text,
            self.max_unit,
        )?)
    }
}

/// Everything that is remembered between runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub scan_mode: ScanMode,
    pub size_filter: SavedSizeFilter,
    pub last_start_path: Option<PathBuf>,
    /// Width and height in logical pixels; `None` until the user resized the window.
    pub window_size: Option<(u32, u32)>,
    pub theme: ThemeChoice,
}

/// How a load went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadStatus {
    /// Read as is.
    Loaded,
    /// No file yet: defaults.
    Missing,
    /// The file was not valid settings: defaults (AC-12.2).
    Damaged,
    /// The file was readable but some values were not valid: those fell back to defaults.
    Repaired,
}

impl Settings {
    /// Reads `path`. Never fails: a missing or damaged file gives defaults and says so.
    pub fn load_from(path: &Path) -> (Settings, LoadStatus) {
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return (Settings::default(), LoadStatus::Missing)
            }
            Err(_) => return (Settings::default(), LoadStatus::Damaged),
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return (Settings::default(), LoadStatus::Damaged);
        }
        let Ok(bytes) = fs::read(path) else {
            return (Settings::default(), LoadStatus::Damaged);
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return (Settings::default(), LoadStatus::Damaged);
        };
        match Self::from_json(text.trim_start_matches('\u{feff}')) {
            Some((s, clean)) => (
                s,
                if clean {
                    LoadStatus::Loaded
                } else {
                    LoadStatus::Repaired
                },
            ),
            None => (Settings::default(), LoadStatus::Damaged),
        }
    }

    /// Reads the settings file of this platform. A damaged or partly bad file is replaced by a
    /// clean one now (AC-12.2). If the file cannot be written the defaults are still returned.
    pub fn load() -> (Settings, LoadStatus) {
        let Some(path) = default_path() else {
            return (Settings::default(), LoadStatus::Missing);
        };
        let (s, status) = Self::load_from(&path);
        if matches!(status, LoadStatus::Damaged | LoadStatus::Repaired) {
            let _ = s.save_to(&path);
        }
        (s, status)
    }

    /// Saves to the settings file of this platform.
    pub fn save(&self) -> Result<(), CoreError> {
        let path = default_path()
            .ok_or_else(|| CoreError::Io("No place to keep settings was found.".into()))?;
        self.save_to(&path)
    }

    /// Writes `path` (and its folder if needed): to a temporary file next to it first, then
    /// moved into place, so a crash never leaves half a file. This and the history are the
    /// only files the app writes besides the CSV (AC-9.6).
    pub fn save_to(&self, path: &Path) -> Result<(), CoreError> {
        let io = |e: std::io::Error| CoreError::Io(format!("Could not save settings: {e}"));
        let dir = path
            .parent()
            .ok_or_else(|| CoreError::Io("Invalid settings location.".into()))?;
        fs::create_dir_all(dir).map_err(io)?;
        let tmp = path.with_extension("json.tmp");
        {
            let mut f = fs::File::create(&tmp).map_err(io)?;
            f.write_all(self.to_json().as_bytes()).map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            io(e)
        })
    }

    /// The file as text.
    pub fn to_json(&self) -> String {
        let mut o = Vec::new();
        o.push(("version".to_string(), Json::Num(1.0)));
        o.push((
            "scan_mode".into(),
            Json::Str(
                match self.scan_mode {
                    ScanMode::Normal => "normal",
                    ScanMode::Performance => "performance",
                }
                .into(),
            ),
        ));
        let f = &self.size_filter;
        o.push((
            "size_filter".into(),
            Json::Obj(vec![
                ("min".into(), Json::Str(f.min_text.clone())),
                ("min_unit".into(), Json::Str(unit_name(f.min_unit).into())),
                ("max".into(), Json::Str(f.max_text.clone())),
                ("max_unit".into(), Json::Str(unit_name(f.max_unit).into())),
            ]),
        ));
        if let Some(p) = self.last_start_path.as_ref().and_then(|p| p.to_str()) {
            o.push(("last_start_path".into(), Json::Str(p.to_string())));
        }
        if let Some((w, h)) = self.window_size {
            o.push((
                "window".into(),
                Json::Obj(vec![
                    ("width".into(), Json::Num(f64::from(w))),
                    ("height".into(), Json::Num(f64::from(h))),
                ]),
            ));
        }
        o.push(("theme".into(), Json::Str(self.theme.as_str().into())));
        let mut out = String::new();
        Json::Obj(o).write(&mut out, 0);
        out.push('\n');
        out
    }

    /// `Some((settings, clean))`; `clean` is false when a value had to be replaced. `None`
    /// when the text is not a JSON object.
    fn from_json(text: &str) -> Option<(Settings, bool)> {
        let Json::Obj(fields) = Json::parse(text)? else {
            return None;
        };
        let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
        let mut s = Settings::default();
        let mut clean = true;
        if let Some(v) = get("scan_mode") {
            match v.as_str() {
                Some("normal") => s.scan_mode = ScanMode::Normal,
                Some("performance") => s.scan_mode = ScanMode::Performance,
                _ => clean = false,
            }
        }
        if let Some(v) = get("theme") {
            match v.as_str().and_then(ThemeChoice::parse) {
                Some(t) => s.theme = t,
                None => clean = false,
            }
        }
        if let Some(v) = get("last_start_path") {
            match v.as_str() {
                Some(p) if !p.is_empty() && !p.contains('\0') => {
                    s.last_start_path = Some(PathBuf::from(p))
                }
                _ => clean = false,
            }
        }
        if let Some(v) = get("window") {
            let dim = |k: &str| {
                v.get(k)
                    .and_then(Json::as_f64)
                    .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= f64::from(u32::MAX))
                    .map(|n| n as u32)
                    .filter(|n| WINDOW_RANGE.contains(n))
            };
            match (dim("width"), dim("height")) {
                (Some(w), Some(h)) => s.window_size = Some((w, h)),
                _ => clean = false,
            }
        }
        if let Some(v) = get("size_filter") {
            match parse_filter(v) {
                Some(f) => s.size_filter = f,
                None => clean = false,
            }
        }
        Some((s, clean))
    }
}

/// The settings file of this platform, if the platform has an app-data folder.
pub fn default_path() -> Option<PathBuf> {
    platform::current().app_dirs().map(|d| d.settings)
}

fn unit_name(u: SizeUnit) -> &'static str {
    match u {
        SizeUnit::B => "B",
        SizeUnit::KB => "KB",
        SizeUnit::MB => "MB",
        SizeUnit::GB => "GB",
    }
}

fn parse_unit(s: &str) -> Option<SizeUnit> {
    match s {
        "B" => Some(SizeUnit::B),
        "KB" => Some(SizeUnit::KB),
        "MB" => Some(SizeUnit::MB),
        "GB" => Some(SizeUnit::GB),
        _ => None,
    }
}

fn parse_filter(v: &Json) -> Option<SavedSizeFilter> {
    let text = |k: &str| {
        v.get(k)
            .and_then(Json::as_str)
            .filter(|t| t.chars().count() <= MAX_FILTER_TEXT)
            .map(str::to_string)
    };
    let f = SavedSizeFilter {
        min_text: text("min")?,
        min_unit: parse_unit(v.get("min_unit")?.as_str()?)?,
        max_text: text("max")?,
        max_unit: parse_unit(v.get("max_unit")?.as_str()?)?,
    };
    // Only a filter the boxes accept comes back.
    f.filter().ok()?;
    Some(f)
}

// ---------------------------------------------------------------------------
// A small JSON reader and writer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Deepest nesting the reader accepts.
const MAX_DEPTH: usize = 16;

impl Json {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Obj(f) => f.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn parse(text: &str) -> Option<Json> {
        let mut p = Parser {
            b: text.as_bytes(),
            i: 0,
        };
        let v = p.value(0)?;
        p.ws();
        (p.i == p.b.len()).then_some(v)
    }

    fn write(&self, out: &mut String, indent: usize) {
        let pad = |out: &mut String, n: usize| out.push_str(&"  ".repeat(n));
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Num(n) => out.push_str(&format!("{n}")),
            Self::Str(s) => write_string(out, s),
            Self::Arr(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    v.write(out, indent);
                }
                out.push(']');
            }
            Self::Obj(fields) => {
                out.push_str("{\n");
                for (i, (k, v)) in fields.iter().enumerate() {
                    pad(out, indent + 1);
                    write_string(out, k);
                    out.push_str(": ");
                    v.write(out, indent + 1);
                    if i + 1 < fields.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                pad(out, indent);
                out.push('}');
            }
        }
    }
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.b.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    fn lit(&mut self, word: &str) -> Option<()> {
        self.b[self.i..]
            .starts_with(word.as_bytes())
            .then(|| self.i += word.len())
    }

    fn value(&mut self, depth: usize) -> Option<Json> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.ws();
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut fields = Vec::new();
                self.ws();
                if self.eat(b'}').is_some() {
                    return Some(Json::Obj(fields));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    self.eat(b':')?;
                    let v = self.value(depth + 1)?;
                    fields.push((k, v));
                    self.ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b'}')?;
                    return Some(Json::Obj(fields));
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.eat(b']').is_some() {
                    return Some(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    if self.eat(b',').is_some() {
                        continue;
                    }
                    self.eat(b']')?;
                    return Some(Json::Arr(items));
                }
            }
            b'"' => self.string().map(Json::Str),
            b't' => self.lit("true").map(|_| Json::Bool(true)),
            b'f' => self.lit("false").map(|_| Json::Bool(false)),
            b'n' => self.lit("null").map(|_| Json::Null),
            _ => self.number(),
        }
    }

    fn number(&mut self) -> Option<Json> {
        let start = self.i;
        while matches!(
            self.b.get(self.i),
            Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
        ) {
            self.i += 1;
        }
        let n: f64 = std::str::from_utf8(&self.b[start..self.i])
            .ok()?
            .parse()
            .ok()?;
        n.is_finite().then_some(Json::Num(n))
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let mut code = self.hex4()?;
                            if (0xD800..0xDC00).contains(&code) {
                                // A high surrogate must be followed by a low one.
                                self.lit("\\u")?;
                                let low = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&low) {
                                    return None;
                                }
                                code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            }
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                c if c < 0x20 => return None,
                _ => {
                    // Copy one whole UTF-8 character.
                    let start = self.i - 1;
                    let len = match c {
                        0x00..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        _ => 4,
                    };
                    let chunk = self.b.get(start..start + len)?;
                    out.push_str(std::str::from_utf8(chunk).ok()?);
                    self.i = start + len;
                }
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = self.b.get(self.i..self.i + 4)?;
        self.i += 4;
        u32::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fl-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample() -> Settings {
        Settings {
            scan_mode: ScanMode::Performance,
            size_filter: SavedSizeFilter {
                min_text: "2.5".into(),
                min_unit: SizeUnit::GB,
                max_text: "".into(),
                max_unit: SizeUnit::KB,
            },
            last_start_path: Some(PathBuf::from(r#"D:\Data "quoted" é 日本\x"#)),
            window_size: Some((1280, 800)),
            theme: ThemeChoice::Dark,
        }
    }

    #[test]
    fn defaults_follow_the_plan() {
        let s = Settings::default();
        assert_eq!(s.scan_mode, ScanMode::Normal);
        assert_eq!(s.theme, ThemeChoice::System);
        assert_eq!(s.window_size, None);
        assert_eq!(s.last_start_path, None);
        assert!(!s.size_filter.filter().unwrap().is_active());
    }

    #[test]
    fn save_and_load_round_trip_every_field() {
        let d = dir("roundtrip");
        let f = d.join("sub").join("settings.json");
        sample().save_to(&f).unwrap();
        let (s, status) = Settings::load_from(&f);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(s, sample());
        assert_eq!(s.size_filter.filter().unwrap().min, Some(2_684_354_560));
        // No temporary file is left next to it.
        let names: Vec<_> = fs::read_dir(f.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("settings.json")]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn saving_twice_replaces_the_file() {
        let d = dir("twice");
        let f = d.join("settings.json");
        sample().save_to(&f).unwrap();
        let mut s = sample();
        s.theme = ThemeChoice::Light;
        s.window_size = None;
        s.save_to(&f).unwrap();
        assert_eq!(Settings::load_from(&f).0, s);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let d = dir("missing");
        let (s, status) = Settings::load_from(&d.join("settings.json"));
        assert_eq!(status, LoadStatus::Missing);
        assert_eq!(s, Settings::default());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn damaged_files_are_ignored() {
        let d = dir("damaged");
        let f = d.join("settings.json");
        let bad: [&[u8]; 8] = [
            b"",
            b"{",
            b"not json at all",
            b"[1, 2, 3]",
            b"{\"theme\": \"dark\"} trailing",
            b"\xff\xfe\x00 binary",
            b"{\"theme\": \"dark\",}",
            b"\"just a string\"",
        ];
        for content in bad {
            fs::write(&f, content).unwrap();
            let (s, status) = Settings::load_from(&f);
            assert_eq!(status, LoadStatus::Damaged, "{content:?}");
            assert_eq!(s, Settings::default());
        }
        // Too big to be settings.
        fs::write(&f, vec![b' '; 70_000]).unwrap();
        assert_eq!(Settings::load_from(&f).1, LoadStatus::Damaged);
        // A folder where the file should be.
        let sub = d.join("dir.json");
        fs::create_dir(&sub).unwrap();
        assert_eq!(Settings::load_from(&sub).1, LoadStatus::Damaged);
        // Deep nesting does not overflow the stack.
        fs::write(&f, "[".repeat(5000)).unwrap();
        assert_eq!(Settings::load_from(&f).1, LoadStatus::Damaged);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn bad_values_fall_back_one_by_one() {
        let d = dir("repaired");
        let f = d.join("settings.json");
        fs::write(
            &f,
            r#"{"scan_mode": "turbo", "theme": "dark", "window": {"width": 10, "height": 800},
               "size_filter": {"min": "5", "min_unit": "MB", "max": "1", "max_unit": "MB"},
               "last_start_path": 7, "unknown_future_field": [1, {"a": null}]}"#,
        )
        .unwrap();
        let (s, status) = Settings::load_from(&f);
        assert_eq!(status, LoadStatus::Repaired);
        assert_eq!(s.scan_mode, ScanMode::Normal);
        assert_eq!(s.theme, ThemeChoice::Dark);
        assert_eq!(s.window_size, None); // 10 px wide is not a window
        assert_eq!(s.size_filter, SavedSizeFilter::default()); // min above max
        assert_eq!(s.last_start_path, None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn unknown_fields_and_missing_fields_are_fine() {
        let d = dir("forward");
        let f = d.join("settings.json");
        fs::write(&f, "\u{feff}{\"theme\": \"light\", \"future\": true}").unwrap();
        let (s, status) = Settings::load_from(&f);
        assert_eq!(status, LoadStatus::Loaded);
        assert_eq!(s.theme, ThemeChoice::Light);
        assert_eq!(s.scan_mode, ScanMode::Normal);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn json_strings_survive_escapes_and_unicode() {
        let tricky = "a\"b\\c\nd\te\u{1}f é 日本 😀";
        let mut out = String::new();
        Json::Str(tricky.into()).write(&mut out, 0);
        assert_eq!(Json::parse(&out), Some(Json::Str(tricky.into())));
        assert_eq!(
            Json::parse(r#""\ud83d\ude00 \u00e9""#),
            Some(Json::Str("😀 é".into()))
        );
        assert_eq!(Json::parse(r#""\ud83d""#), None); // lone surrogate
        assert!(Json::parse("[1, 2.5, -3e2, true, null]").is_some());
    }

    #[test]
    fn the_file_is_small_and_lives_in_the_app_data_folder() {
        assert!(sample().to_json().len() < 1024);
        if let Some(p) = default_path() {
            assert!(p.ends_with("settings.json"));
            assert!(p.to_string_lossy().contains("FolderLookup"));
        }
    }
}
