//! Look of the app: the colours, fonts and widget styles of `app\design\style.css` (task D1),
//! in a light and a dark variant (AC-12.3).
//!
//! Every screen takes a [`Tokens`] value and builds its styles from it, so switching the theme
//! needs no restart: the next frame is drawn with the other set.

use iced::font::{Family, Weight};
use iced::theme::Mode;
use iced::widget::{button, checkbox, container, progress_bar, radio, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme};

/// Hex `0xRRGGBB` to a colour, usable in constants.
const fn hex(rgb: u32) -> Color {
    Color {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

/// What the user chose for the theme (AC-12.3). The default follows the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    /// The colours to draw with, given what the system currently asks for.
    pub fn tokens(self, system: Mode) -> Tokens {
        match self {
            Self::Light => LIGHT,
            Self::Dark => DARK,
            Self::System => match system {
                Mode::Dark => DARK,
                _ => LIGHT,
            },
        }
    }
}

/// Colour of one kind of badge, banner or box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneColors {
    pub bg: Color,
    pub ink: Color,
    pub line: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Note,
    Warn,
    Bad,
    Good,
    Plain,
}

/// All colours of one theme. Names follow the CSS variables in `style.css`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    pub chrome: Color,
    pub chrome_ink: Color,
    pub ground: Color,
    pub surface: Color,
    pub sunken: Color,
    pub line: Color,
    pub line_strong: Color,
    pub ink: Color,
    pub ink_2: Color,
    pub ink_3: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    pub accent_soft: Color,
    pub measure: Color,
    pub mark: Color,
    note: ToneColors,
    warn: ToneColors,
    bad: ToneColors,
    good: ToneColors,
}

impl Tokens {
    pub fn tone(&self, tone: Tone) -> ToneColors {
        match tone {
            Tone::Note => self.note,
            Tone::Warn => self.warn,
            Tone::Bad => self.bad,
            Tone::Good => self.good,
            Tone::Plain => ToneColors {
                bg: self.sunken,
                ink: self.ink_2,
                line: self.line,
            },
        }
    }

    /// The Iced base theme that matches these tokens, so built-in parts (scrollbars and so on)
    /// start from the right brightness.
    pub fn base_theme(&self) -> Theme {
        if self.dark {
            Theme::Dark
        } else {
            Theme::Light
        }
    }
}

const fn tone(bg: u32, ink: u32, line: u32) -> ToneColors {
    ToneColors {
        bg: hex(bg),
        ink: hex(ink),
        line: hex(line),
    }
}

pub const LIGHT: Tokens = Tokens {
    dark: false,
    chrome: hex(0x0c3b49),
    chrome_ink: hex(0xe9f4f7),
    ground: hex(0xedf1f4),
    surface: hex(0xffffff),
    sunken: hex(0xe2e8ed),
    line: hex(0xcbd4dc),
    line_strong: hex(0x7b8a97),
    ink: hex(0x14202a),
    ink_2: hex(0x43525f),
    ink_3: hex(0x586774),
    accent: hex(0x0a5a70),
    accent_hover: hex(0x08485a),
    on_accent: hex(0xffffff),
    accent_soft: hex(0xd6e8ee),
    measure: hex(0x1f86a1),
    mark: hex(0xe9a91c),
    note: tone(0xfdf1d2, 0x694600, 0xdfb757),
    warn: tone(0xfbe3d8, 0x86300f, 0xdd9b7d),
    bad: tone(0xfae0e2, 0x951c2b, 0xd98b94),
    good: tone(0xd9efe2, 0x175c39, 0x8cc3a3),
};

pub const DARK: Tokens = Tokens {
    dark: true,
    chrome: hex(0x071b22),
    chrome_ink: hex(0xdcebf0),
    ground: hex(0x101c22),
    surface: hex(0x17262e),
    sunken: hex(0x0b151a),
    line: hex(0x2c404a),
    line_strong: hex(0x6d8591),
    ink: hex(0xe7eff3),
    ink_2: hex(0xb1c1ca),
    ink_3: hex(0x94a7b1),
    accent: hex(0x62bfd6),
    accent_hover: hex(0x84cfe2),
    on_accent: hex(0x06222b),
    accent_soft: hex(0x1c414e),
    measure: hex(0x3fa3be),
    mark: hex(0xf0b73a),
    note: tone(0x3a2f12, 0xf6d88e, 0x7d6426),
    warn: tone(0x42241a, 0xffc0a4, 0x8a4b34),
    bad: tone(0x431e24, 0xffb5bd, 0x8c3f4a),
    good: tone(0x17382a, 0xa3e0bf, 0x34714f),
};

// ---------------------------------------------------------------------------
// Fonts. Bahnschrift (titles, figures) and Segoe UI ship with Windows 10 and 11; elsewhere the
// system falls back to its default sans-serif.
// ---------------------------------------------------------------------------

/// Body font.
pub const BODY: Font = Font::with_name("Segoe UI");

/// Bold body font.
pub const BODY_BOLD: Font = Font {
    family: Family::Name("Segoe UI"),
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

/// Titles.
pub const DISPLAY_BOLD: Font = Font {
    family: Family::Name("Bahnschrift"),
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

/// Large figures.
pub const DISPLAY: Font = Font::with_name("Bahnschrift");

// ---------------------------------------------------------------------------
// Widget styles
// ---------------------------------------------------------------------------

/// Which fill a container has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Ground,
    Surface,
    Chrome,
}

fn border(color: Color, width: f32, radius: f32) -> Border {
    Border {
        color,
        width,
        radius: radius.into(),
    }
}

/// A plain filled area.
pub fn area(t: Tokens, fill: Fill) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let (bg, ink) = match fill {
            Fill::Ground => (t.ground, t.ink),
            Fill::Surface => (t.surface, t.ink),
            Fill::Chrome => (t.chrome, t.chrome_ink),
        };
        container::Style {
            text_color: Some(ink),
            background: Some(Background::Color(bg)),
            ..container::Style::default()
        }
    }
}

/// A filled area with a thin line on every side and rounded corners.
pub fn card(t: Tokens) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        text_color: Some(t.ink),
        background: Some(Background::Color(t.surface)),
        border: border(t.line, 1.0, 6.0),
        ..container::Style::default()
    }
}

/// A banner or badge of one tone. `radius` is 0 for full-width banners.
pub fn toned(t: Tokens, tone: Tone, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let c = t.tone(tone);
        container::Style {
            text_color: Some(c.ink),
            background: Some(Background::Color(c.bg)),
            border: border(c.line, 1.0, radius),
            ..container::Style::default()
        }
    }
}

/// A thin line (vertical or horizontal separator).
pub fn rule(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(color)),
        ..container::Style::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    /// Outlined button.
    Normal,
    /// Filled with the accent colour.
    Main,
    /// No frame, accent text.
    Quiet,
    /// Same look as Normal, but on the dark title bar.
    OnChrome,
    /// On the dark title bar and selected.
    OnChromeSelected,
}

pub fn button_style(t: Tokens, kind: Btn) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let disabled = matches!(status, button::Status::Disabled);
        let (bg, ink, line) = match kind {
            Btn::Normal => (
                Some(if hovered { t.accent_soft } else { t.surface }),
                t.ink,
                t.line_strong,
            ),
            Btn::Main => {
                let c = if hovered { t.accent_hover } else { t.accent };
                (Some(c), t.on_accent, c)
            }
            Btn::Quiet => (
                hovered.then_some(t.accent_soft),
                t.accent,
                Color::TRANSPARENT,
            ),
            Btn::OnChrome => (
                hovered.then_some(Color {
                    a: 0.18,
                    ..t.chrome_ink
                }),
                t.chrome_ink,
                Color {
                    a: 0.45,
                    ..t.chrome_ink
                },
            ),
            Btn::OnChromeSelected => (Some(t.chrome_ink), t.chrome, t.chrome_ink),
        };
        if disabled {
            return button::Style {
                background: Some(Background::Color(t.sunken)),
                text_color: t.ink_3,
                border: border(t.line, 1.0, 3.0),
                shadow: Shadow::default(),
                snap: true,
            };
        }
        button::Style {
            background: bg.map(Background::Color),
            text_color: ink,
            border: border(line, 1.0, 3.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The frame of a drive card; it gets the accent line when the drive is in the queue.
pub fn drive_card_frame(t: Tokens, selected: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| {
        let (bg, line, width) = if selected {
            (t.accent_soft, t.accent, 2.0)
        } else {
            (t.surface, t.line, 1.0)
        };
        container::Style {
            text_color: Some(t.ink),
            background: Some(Background::Color(bg)),
            border: border(line, width, 6.0),
            ..container::Style::default()
        }
    }
}

/// The upper part of a drive card, which selects the drive. It shows a line when pointed at.
pub fn card_select_style(t: Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let line = if hovered {
            t.accent
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: None,
            text_color: t.ink,
            border: border(line, 1.0, 4.0),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn input_style(
    t: Tokens,
    invalid: bool,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        let (line, width) = if invalid {
            (t.tone(Tone::Bad).ink, 2.0)
        } else if focused {
            (t.accent, 2.0)
        } else {
            (t.line_strong, 1.0)
        };
        text_input::Style {
            background: Background::Color(t.surface),
            border: border(line, width, 3.0),
            icon: t.ink_3,
            placeholder: t.ink_3,
            value: t.ink,
            selection: t.accent_soft,
        }
    }
}

pub fn radio_style(t: Tokens) -> impl Fn(&Theme, radio::Status) -> radio::Style {
    move |_, status| {
        let hovered = matches!(status, radio::Status::Hovered { .. });
        radio::Style {
            background: Background::Color(t.surface),
            dot_color: t.accent,
            border_width: if hovered { 2.0 } else { 1.0 },
            border_color: if hovered { t.accent } else { t.line_strong },
            text_color: Some(t.ink),
        }
    }
}

pub fn checkbox_style(t: Tokens) -> impl Fn(&Theme, checkbox::Status) -> checkbox::Style {
    move |_, status| {
        let checked = match status {
            checkbox::Status::Active { is_checked }
            | checkbox::Status::Hovered { is_checked }
            | checkbox::Status::Disabled { is_checked } => is_checked,
        };
        checkbox::Style {
            background: Background::Color(if checked { t.accent } else { t.surface }),
            icon_color: t.on_accent,
            border: border(if checked { t.accent } else { t.line_strong }, 1.0, 3.0),
            text_color: Some(t.ink),
        }
    }
}

/// The ruler from the mockups: a thin measuring bar.
pub fn ruler_style(t: Tokens) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(t.sunken),
        bar: Background::Color(t.measure),
        border: border(t.line, 1.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_exact() {
        let c = hex(0x0a5a70);
        assert_eq!((c.r * 255.0).round() as u8, 0x0a);
        assert_eq!((c.g * 255.0).round() as u8, 0x5a);
        assert_eq!((c.b * 255.0).round() as u8, 0x70);
    }

    #[test]
    fn system_choice_follows_the_system_and_explicit_choice_wins() {
        assert_eq!(ThemeChoice::System.tokens(Mode::Dark), DARK);
        assert_eq!(ThemeChoice::System.tokens(Mode::Light), LIGHT);
        assert_eq!(ThemeChoice::System.tokens(Mode::None), LIGHT);
        assert_eq!(ThemeChoice::Light.tokens(Mode::Dark), LIGHT);
        assert_eq!(ThemeChoice::Dark.tokens(Mode::Light), DARK);
    }
}
