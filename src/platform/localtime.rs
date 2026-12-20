//! Local time for dates (task B13 add-on). The core keeps UTC seconds; the screens and the CSV
//! file show local time. Only the offset comes from the operating system
//! ([`Platform::local_utc_offset`](super::Platform::local_utc_offset)); the calendar maths here
//! is portable and has no time-zone data of its own.

/// A date and time on the wall clock of the user's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// Seconds east of UTC that were applied.
    pub utc_offset: i32,
}

impl LocalTime {
    /// `2026-12-19 14:05`
    pub fn short(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute
        )
    }

    /// `2026-12-19 14:05:09`
    pub fn long(&self) -> String {
        format!("{}:{:02}", self.short(), self.second)
    }
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + i64::from(m <= 2)) as i32, m, d)
}

/// (year, month, day) to days since 1970-01-01. The inverse of [`civil_from_days`].
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Splits UTC seconds plus `offset` seconds into calendar fields.
pub fn with_offset(utc_secs: i64, offset: i32) -> LocalTime {
    let t = utc_secs.saturating_add(i64::from(offset));
    let days = t.div_euclid(86_400);
    let rest = t.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    LocalTime {
        year,
        month,
        day,
        hour: (rest / 3600) as u32,
        minute: (rest % 3600 / 60) as u32,
        second: (rest % 60) as u32,
        utc_offset: offset,
    }
}

/// UTC seconds since 1970 to local time, with the offset of the current platform at that moment
/// (daylight saving included).
pub fn to_local(utc_secs: i64) -> LocalTime {
    with_offset(utc_secs, super::current().local_utc_offset(utc_secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_round_trips_and_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for d in (-800_000..800_000).step_by(997) {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }

    #[test]
    fn offset_moves_the_day_and_clock() {
        // 2026-12-19 23:30:00 UTC.
        let utc = days_from_civil(2026, 12, 19) * 86_400 + 23 * 3600 + 1800;
        let l = with_offset(utc, 7 * 3600);
        assert_eq!(l.long(), "2026-12-20 06:30:00");
        assert_eq!(l.utc_offset, 25_200);
        let l = with_offset(utc, -(5 * 3600 + 1800));
        assert_eq!(l.short(), "2026-12-19 18:00");
        assert_eq!(with_offset(0, 0).short(), "1970-01-01 00:00");
        assert_eq!(with_offset(-1, 0).long(), "1969-12-31 23:59:59");
    }

    #[test]
    fn current_platform_gives_a_plausible_offset() {
        let l = to_local(1_800_000_000);
        println!(
            "local time of 1800000000: {} (offset {} s)",
            l.long(),
            l.utc_offset
        );
        assert!((-14 * 3600..=14 * 3600).contains(&l.utc_offset));
        assert!(l.year >= 2027);
    }
}
