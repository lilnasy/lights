//! The daemon's log: one line per event on stderr, which launchd writes to
//! `/Library/Logs/lights/lights.log`. Secrets never reach this module.

use std::fmt::Display;
use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// Log one event from `subsystem` (`wiz`, `homekit`, `control`, ...).
pub fn event(subsystem: &str, message: impl Display) {
    let line = format!("{} {subsystem}: {message}\n", timestamp(SystemTime::now()));
    // Nowhere to report a failed log write; the daemon carries on.
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

/// `at` as ISO-8601 UTC with milliseconds: `2026-11-25T09:30:00.123Z`.
/// Times before 1970 (a badly set clock) print as the epoch.
pub fn timestamp(at: SystemTime) -> String {
    let since_epoch = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs();
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60,
        since_epoch.subsec_millis(),
    )
}

/// Proleptic Gregorian (year, month, day) for a count of days since
/// 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468; // days since 0000-03-01
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(seconds: u64) -> String {
        timestamp(UNIX_EPOCH + Duration::from_secs(seconds))
    }

    /// Vectors from BSD `date -u -r <seconds> +%Y-%m-%dT%H:%M:%SZ` on the Mac.
    #[test]
    fn matches_bsd_date() {
        assert_eq!(at(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(at(68_169_600), "1972-02-29T00:00:00.000Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00.000Z");
        assert_eq!(at(1_700_000_000), "2023-11-14T22:13:20.000Z");
        assert_eq!(at(1_798_675_199), "2026-12-30T23:59:59.000Z");
        assert_eq!(at(4_102_444_800), "2100-01-01T00:00:00.000Z");
    }

    #[test]
    fn keeps_milliseconds_and_clamps_pre_epoch() {
        let later = UNIX_EPOCH + Duration::from_millis(1_700_000_000_042);
        assert_eq!(timestamp(later), "2023-11-14T22:13:20.042Z");
        let before = UNIX_EPOCH - Duration::from_secs(5);
        assert_eq!(timestamp(before), "1970-01-01T00:00:00.000Z");
    }
}
