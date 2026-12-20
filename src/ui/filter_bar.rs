//! The search and size filter bar of the results screen (task F5, AC-7.1 to AC-7.3, AC-7.5).
//!
//! This file only holds what the user typed and turns it into a [`SizeFilter`]. The query itself
//! runs in the core, off the UI thread, through `QueryRunner` (see `results.rs`). Sort is chosen
//! with the column headers of the list, so it lives in `results.rs`.
//!
//! An invalid size (text, or a minimum above the maximum) shows an inline error under the boxes
//! and keeps the last valid filter, so the list never jumps to a half-typed value.

use std::fmt;

use folder_lookup::core::contract::{FilterError, FilterField, SizeFilter, SizeUnit};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, pick_list, row, text, text_input};
use iced::{Alignment, Border, Element, Length, Theme};

use super::theme::{self, Tokens, Tone};

/// A size unit as the pick list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit(pub SizeUnit);

impl Unit {
    pub const ALL: [Unit; 4] = [
        Unit(SizeUnit::B),
        Unit(SizeUnit::KB),
        Unit(SizeUnit::MB),
        Unit(SizeUnit::GB),
    ];
}

impl fmt::Display for Unit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            SizeUnit::B => "B",
            SizeUnit::KB => "KB",
            SizeUnit::MB => "MB",
            SizeUnit::GB => "GB",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Search(String),
    Min(String),
    Max(String),
    MinUnit(Unit),
    MaxUnit(Unit),
    /// "Clear search and filter".
    Clear,
    /// "Clear" on the hint for a restored size filter: only the size boxes are emptied.
    ClearSize,
}

/// What an update did, so the results screen knows whether to ask the core again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing the query depends on changed (for example, an invalid size was typed).
    None,
    /// Search or size filter changed: run a new query.
    Query,
}

/// What the user typed, and the filter it means.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub search: String,
    min_text: String,
    max_text: String,
    min_unit: Unit,
    max_unit: Unit,
    /// The last valid filter.
    filter: SizeFilter,
    error: Option<FilterError>,
    /// True while the size filter on screen is the remembered one and the user has not touched
    /// the filter bar since (F8: the hint line shows only then).
    restored: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    /// Empty boxes. Units start as in the mockup: MB for the minimum, GB for the maximum.
    pub fn new() -> Self {
        Self {
            search: String::new(),
            min_text: String::new(),
            max_text: String::new(),
            min_unit: Unit(SizeUnit::MB),
            max_unit: Unit(SizeUnit::GB),
            filter: SizeFilter::default(),
            error: None,
            restored: false,
        }
    }

    /// The valid size filter to query with.
    pub fn filter(&self) -> SizeFilter {
        self.filter
    }

    #[allow(dead_code)] // used by tests and the demo
    pub fn error(&self) -> Option<FilterError> {
        self.error
    }

    /// True while a search or size filter is on (the list is then flat, AC-7.6).
    pub fn is_active(&self) -> bool {
        !self.search.is_empty() || self.filter.is_active()
    }

    /// What to save for AC-7.5 (the app writes it to the settings file): the texts and units.
    pub fn saved(&self) -> (String, SizeUnit, String, SizeUnit) {
        (
            self.min_text.clone(),
            self.min_unit.0,
            self.max_text.clone(),
            self.max_unit.0,
        )
    }

    /// Puts back a saved size filter (AC-7.5). The app calls this with the stored values.
    pub fn restore(&mut self, min: &str, min_unit: SizeUnit, max: &str, max_unit: SizeUnit) {
        self.min_text = min.to_string();
        self.max_text = max.to_string();
        self.min_unit = Unit(min_unit);
        self.max_unit = Unit(max_unit);
        self.reparse();
        self.restored = self.filter.is_active();
    }

    /// `10 MB to 2 GB`, `at least 10 MB` or `at most 2 GB`, while a remembered size filter is
    /// on and untouched; `None` otherwise.
    pub fn restored_hint(&self) -> Option<String> {
        if !self.restored || !self.filter.is_active() {
            return None;
        }
        let part = |text: &str, unit: Unit| {
            let text = text.trim();
            (!text.is_empty()).then(|| format!("{text} {unit}"))
        };
        match (
            part(&self.min_text, self.min_unit),
            part(&self.max_text, self.max_unit),
        ) {
            (Some(min), Some(max)) => Some(format!("{min} to {max}")),
            (Some(min), None) => Some(format!("at least {min}")),
            (None, Some(max)) => Some(format!("at most {max}")),
            (None, None) => None,
        }
    }

    pub fn update(&mut self, message: Message) -> Change {
        self.restored = false;
        match message {
            Message::Search(s) => {
                self.search = s;
                Change::Query
            }
            Message::Min(s) => {
                self.min_text = s;
                self.reparse_changed()
            }
            Message::Max(s) => {
                self.max_text = s;
                self.reparse_changed()
            }
            Message::MinUnit(u) => {
                self.min_unit = u;
                self.reparse_changed()
            }
            Message::MaxUnit(u) => {
                self.max_unit = u;
                self.reparse_changed()
            }
            Message::ClearSize => {
                let before = self.filter;
                self.min_text.clear();
                self.max_text.clear();
                self.reparse();
                if self.filter == before {
                    Change::None
                } else {
                    Change::Query
                }
            }
            Message::Clear => {
                *self = Self {
                    min_unit: self.min_unit,
                    max_unit: self.max_unit,
                    ..Self::new()
                };
                Change::Query
            }
        }
    }

    fn reparse_changed(&mut self) -> Change {
        let before = self.filter;
        self.reparse();
        if self.filter == before {
            Change::None
        } else {
            Change::Query
        }
    }

    fn reparse(&mut self) {
        match SizeFilter::parse(
            &self.min_text,
            self.min_unit.0,
            &self.max_text,
            self.max_unit.0,
        ) {
            Ok(f) => {
                self.filter = f;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Search box, size boxes and the inline error. The buttons on the right are added by the
    /// results screen.
    pub fn view<'a>(&'a self, t: Tokens) -> Element<'a, Message> {
        let search = text_input("Search by name", &self.search)
            .on_input(Message::Search)
            .padding([6, 10])
            .size(14)
            .width(Length::Fill)
            .style(theme::input_style(t, false));
        let bad_min = matches!(
            self.error,
            Some(FilterError::NotANumber(FilterField::Min) | FilterError::MinAboveMax)
        );
        let bad_max = matches!(self.error, Some(FilterError::NotANumber(FilterField::Max)));
        let amount = |value: &'a str, bad: bool, on: fn(String) -> Message| {
            text_input("", value)
                .on_input(on)
                .padding([6, 8])
                .size(14)
                .width(72)
                .style(theme::input_style(t, bad))
        };
        let unit = |selected: Unit, on: fn(Unit) -> Message| {
            pick_list(Unit::ALL, Some(selected), on)
                .padding([6, 8])
                .text_size(14)
                .width(64)
                .style(unit_style(t))
                .menu_style(menu_style(t))
        };
        let range = row![
            text("Size from").size(14).wrapping(Wrapping::None),
            amount(&self.min_text, bad_min, Message::Min),
            unit(self.min_unit, Message::MinUnit),
            text("to").size(14),
            amount(&self.max_text, bad_max, Message::Max),
            unit(self.max_unit, Message::MaxUnit),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let bad = t.tone(Tone::Bad).ink;
        let mut right = column![range].spacing(5);
        if let Some(error) = self.error {
            right = right.push(
                row![
                    text("\u{26A0}").size(13).color(bad),
                    text(error_text(error))
                        .size(12.5)
                        .color(bad)
                        .wrapping(Wrapping::None),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );
        }
        row![container(search).width(300), right]
            .spacing(18)
            .align_y(Alignment::Start)
            .into()
    }
}

/// Inline error text (AC-7.3). Written for people, not codes.
pub fn error_text(error: FilterError) -> String {
    match error {
        FilterError::NotANumber(_) => "Enter a number, for example 250 or 1.5.".to_string(),
        FilterError::MinAboveMax => "The minimum is larger than the maximum.".to_string(),
    }
}

pub(super) fn unit_style(t: Tokens) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
    move |_, status| {
        let hovered = matches!(
            status,
            pick_list::Status::Hovered | pick_list::Status::Opened { .. }
        );
        pick_list::Style {
            text_color: t.ink,
            placeholder_color: t.ink_3,
            handle_color: t.ink_2,
            background: iced::Background::Color(t.surface),
            border: Border {
                color: if hovered { t.accent } else { t.line_strong },
                width: 1.0,
                radius: 3.0.into(),
            },
        }
    }
}

pub(super) fn menu_style(t: Tokens) -> impl Fn(&Theme) -> iced::overlay::menu::Style {
    move |_| iced::overlay::menu::Style {
        background: iced::Background::Color(t.surface),
        border: Border {
            color: t.line_strong,
            width: 1.0,
            radius: 3.0.into(),
        },
        text_color: t.ink,
        selected_text_color: t.on_accent,
        selected_background: iced::Background::Color(t.accent),
        shadow: iced::Shadow::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_always_asks_for_a_new_query() {
        let mut s = State::new();
        assert_eq!(s.update(Message::Search("mp4".into())), Change::Query);
        assert!(s.is_active());
    }

    #[test]
    fn size_filter_uses_the_chosen_units() {
        let mut s = State::new();
        assert_eq!(s.update(Message::Min("500".into())), Change::Query);
        assert_eq!(s.update(Message::Max("20".into())), Change::Query);
        // 500 MB to 20 GB
        assert_eq!(s.filter().min, Some(500 * 1024 * 1024));
        assert_eq!(s.filter().max, Some(20 * 1024 * 1024 * 1024));
        assert!(s.error().is_none());
    }

    #[test]
    fn text_in_a_size_box_is_an_inline_error_and_keeps_the_last_filter() {
        let mut s = State::new();
        s.update(Message::Min("5".into()));
        let good = s.filter();
        assert_eq!(s.update(Message::Min("5x".into())), Change::None);
        assert_eq!(s.error(), Some(FilterError::NotANumber(FilterField::Min)));
        assert_eq!(s.filter(), good);
        assert_eq!(
            error_text(s.error().unwrap()),
            "Enter a number, for example 250 or 1.5."
        );
        // fixing it clears the error and asks for a query again
        assert_eq!(s.update(Message::Min("6".into())), Change::Query);
        assert!(s.error().is_none());
    }

    #[test]
    fn minimum_above_maximum_is_an_inline_error() {
        let mut s = State::new();
        s.update(Message::MinUnit(Unit(SizeUnit::GB)));
        s.update(Message::Min("5".into()));
        s.update(Message::MaxUnit(Unit(SizeUnit::MB)));
        s.update(Message::Max("200".into()));
        assert_eq!(s.error(), Some(FilterError::MinAboveMax));
        assert_eq!(
            error_text(FilterError::MinAboveMax),
            "The minimum is larger than the maximum."
        );
    }

    #[test]
    fn empty_boxes_mean_no_filter_and_clear_resets_everything_but_units() {
        let mut s = State::new();
        s.update(Message::Search("a".into()));
        s.update(Message::Min("1".into()));
        s.update(Message::MinUnit(Unit(SizeUnit::KB)));
        assert!(s.is_active());
        assert_eq!(s.update(Message::Clear), Change::Query);
        assert!(!s.is_active());
        assert!(s.error().is_none());
        assert_eq!(s.saved().1, SizeUnit::KB);
    }

    #[test]
    fn saved_filter_can_be_restored() {
        let mut s = State::new();
        s.restore("2.5", SizeUnit::GB, "", SizeUnit::GB);
        assert_eq!(s.filter().min, Some(2_684_354_560));
        assert_eq!(s.filter().max, None);
        assert_eq!(s.saved().0, "2.5");
    }

    #[test]
    fn a_restored_size_filter_shows_a_hint_until_the_user_touches_the_bar() {
        let mut s = State::new();
        assert_eq!(s.restored_hint(), None);
        s.restore("10", SizeUnit::MB, "2", SizeUnit::GB);
        assert_eq!(s.restored_hint().as_deref(), Some("10 MB to 2 GB"));
        s.restore("", SizeUnit::MB, "2", SizeUnit::GB);
        assert_eq!(s.restored_hint().as_deref(), Some("at most 2 GB"));
        s.restore("5", SizeUnit::KB, "", SizeUnit::GB);
        assert_eq!(s.restored_hint().as_deref(), Some("at least 5 KB"));
        // Typing anything ends the hint: the boxes now show what is on.
        s.update(Message::Search("a".into()));
        assert_eq!(s.restored_hint(), None);
        // Nothing active, nothing to say.
        s.restore("", SizeUnit::MB, "", SizeUnit::GB);
        assert_eq!(s.restored_hint(), None);
    }

    #[test]
    fn clear_size_empties_only_the_size_boxes() {
        let mut s = State::new();
        s.update(Message::Search("zip".into()));
        s.restore("10", SizeUnit::MB, "", SizeUnit::GB);
        assert!(s.filter().is_active());
        assert_eq!(s.update(Message::ClearSize), Change::Query);
        assert!(!s.filter().is_active());
        assert_eq!(s.restored_hint(), None);
        assert_eq!(s.saved().0, "");
        assert_eq!(s.update(Message::ClearSize), Change::None);
    }
}
