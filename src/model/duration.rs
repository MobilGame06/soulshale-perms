//! Durations as people type them: `1w2d`, `1d12h`, `30m`, `45s`.
//!
//! Rules:
//! * units: `w` = 7 days, `d`, `h`, `m` = minutes, `s`; case-insensitive; a plain number
//!   without a unit is an error; units may appear in any order but each at most once;
//! * terms may be separated by whitespace (`1d 12h`), which is the form `format_duration`
//!   prints; whitespace inside a term (`1 d`) is an error;
//! * `parse_duration` returns milliseconds, rejects empty input, zero, negative signs and
//!   overflow (an error, never a wrap);
//! * `format_duration` prints the two largest non-zero units, e.g. `1d 12h`, `5m 30s`,
//!   `45s`, and `0s` for zero, negative values and anything below one second.

use crate::error::{PermsError, PermsResult};

/// Milliseconds in one second.
const SECOND_MS: i64 = 1_000;
/// Milliseconds in one minute.
const MINUTE_MS: i64 = 60 * SECOND_MS;
/// Milliseconds in one hour.
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// Milliseconds in one day.
const DAY_MS: i64 = 24 * HOUR_MS;
/// Milliseconds in one week (seven days).
const WEEK_MS: i64 = 7 * DAY_MS;

/// Returns the length of a lower-case unit letter in milliseconds.
fn unit_millis(unit: char) -> Option<i64> {
    match unit {
        'w' => Some(WEEK_MS),
        'd' => Some(DAY_MS),
        'h' => Some(HOUR_MS),
        'm' => Some(MINUTE_MS),
        's' => Some(SECOND_MS),
        _ => None,
    }
}

/// Builds the error for a duration that cannot be used.
fn invalid(why: impl Into<String>) -> PermsError {
    PermsError::Invalid(why.into())
}

/// Parses `1d12h` style text into milliseconds.
///
/// Surrounding whitespace is ignored, units are case-insensitive and may come in any
/// order, each at most once. Returns an error for empty text, a total of zero, signs,
/// unknown units, units without numbers, numbers without units and values beyond `i64`.
///
/// # Errors
///
/// Returns [`PermsError::Invalid`] with an English message naming the problem.
pub fn parse_duration(text: &str) -> PermsResult<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid("duration is empty"));
    }

    let mut total: i64 = 0;
    let mut number: Option<i64> = None;
    let mut seen_units: Vec<char> = Vec::new();

    for ch in text.chars() {
        if let Some(digit) = ch.to_digit(10) {
            let current = number.unwrap_or(0);
            let next = current
                .checked_mul(10)
                .and_then(|value| value.checked_add(i64::from(digit)))
                .ok_or_else(|| invalid("duration is too large"))?;
            number = Some(next);
        } else if ch.is_whitespace() {
            if let Some(pending) = number.take() {
                return Err(invalid(format!("number {pending} has no unit")));
            }
        } else if ch == '+' || ch == '-' {
            return Err(invalid(format!(
                "signs are not allowed in durations (found '{ch}')"
            )));
        } else if let Some(unit_ms) = unit_millis(ch.to_ascii_lowercase()) {
            let unit = ch.to_ascii_lowercase();
            let amount = number
                .take()
                .ok_or_else(|| invalid(format!("unit '{unit}' has no number before it")))?;
            if seen_units.contains(&unit) {
                return Err(invalid(format!("unit '{unit}' is given more than once")));
            }
            seen_units.push(unit);
            let part = amount
                .checked_mul(unit_ms)
                .ok_or_else(|| invalid("duration is too large"))?;
            total = total
                .checked_add(part)
                .ok_or_else(|| invalid("duration is too large"))?;
        } else {
            return Err(invalid(format!(
                "unknown unit or character '{ch}' in duration (use w, d, h, m or s)"
            )));
        }
    }

    if let Some(pending) = number {
        return Err(invalid(format!(
            "number {pending} has no unit (use w, d, h, m or s)"
        )));
    }
    if total == 0 {
        return Err(invalid("duration must be greater than zero"));
    }
    Ok(total)
}

/// Formats milliseconds for messages, two units at most.
///
/// The two largest non-zero units are printed, the rest is truncated (no rounding).
/// Zero, negative values and values below one second print as `0s`.
pub fn format_duration(ms: i64) -> String {
    if ms <= 0 {
        return "0s".to_owned();
    }

    let units = [
        (WEEK_MS, 'w'),
        (DAY_MS, 'd'),
        (HOUR_MS, 'h'),
        (MINUTE_MS, 'm'),
        (SECOND_MS, 's'),
    ];
    let mut remaining = ms;
    let mut parts: Vec<String> = Vec::with_capacity(2);
    for (unit_ms, suffix) in units {
        let amount = remaining / unit_ms;
        remaining %= unit_ms;
        if amount > 0 {
            parts.push(format!("{amount}{suffix}"));
            if parts.len() == 2 {
                break;
            }
        }
    }

    if parts.is_empty() {
        "0s".to_owned()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Largest number of weeks whose millisecond value still fits into `i64`.
    const MAX_WEEKS: i64 = i64::MAX / WEEK_MS;

    fn parse_ok(text: &str) -> i64 {
        parse_duration(text).expect("duration should parse")
    }

    fn parse_error(text: &str) -> String {
        match parse_duration(text) {
            Err(PermsError::Invalid(message)) => message,
            other => panic!("expected Invalid error for {text:?}, got {other:?}"),
        }
    }

    #[test]
    fn parses_each_unit() {
        assert_eq!(parse_ok("45s"), 45_000);
        assert_eq!(parse_ok("30m"), 30 * 60_000);
        assert_eq!(parse_ok("12h"), 12 * 3_600_000);
        assert_eq!(parse_ok("3d"), 3 * 86_400_000);
        assert_eq!(parse_ok("2w"), 2 * 7 * 86_400_000);
    }

    #[test]
    fn week_is_seven_days() {
        assert_eq!(parse_ok("1w"), parse_ok("7d"));
    }

    #[test]
    fn minute_unit_is_minutes_not_months() {
        assert_eq!(parse_ok("90m"), parse_ok("1h30m"));
    }

    #[test]
    fn parses_combinations() {
        assert_eq!(parse_ok("1d12h"), 129_600_000);
        assert_eq!(parse_ok("1w2d"), 9 * 86_400_000);
        assert_eq!(parse_ok("5m30s"), 330_000);
        assert_eq!(parse_ok("1w2d3h4m5s"), 788_645_000);
    }

    #[test]
    fn units_may_come_in_any_order() {
        assert_eq!(parse_ok("30m1w"), parse_ok("1w30m"));
        assert_eq!(parse_ok("45s2h1d"), parse_ok("1d2h45s"));
    }

    #[test]
    fn is_case_insensitive() {
        assert_eq!(parse_ok("90M"), parse_ok("90m"));
        assert_eq!(parse_ok("1D12H"), parse_ok("1d12h"));
        assert_eq!(parse_ok("2W"), parse_ok("2w"));
        assert_eq!(parse_ok("45S"), parse_ok("45s"));
    }

    #[test]
    fn trims_surrounding_whitespace() {
        assert_eq!(parse_ok("  1d  "), 86_400_000);
        assert_eq!(parse_ok("\t45s\n"), 45_000);
    }

    #[test]
    fn accepts_whitespace_between_terms() {
        assert_eq!(parse_ok("1d 12h"), parse_ok("1d12h"));
    }

    #[test]
    fn rejects_plain_number_without_unit() {
        assert!(parse_error("1000").contains("no unit"));
        assert!(parse_error("1d 5").contains("no unit"));
    }

    #[test]
    fn rejects_number_separated_from_its_unit() {
        assert!(parse_error("1 d").contains("no unit"));
    }

    #[test]
    fn rejects_empty_text() {
        assert!(parse_error("").contains("empty"));
        assert!(parse_error("   ").contains("empty"));
    }

    #[test]
    fn rejects_zero_total() {
        assert!(parse_error("0s").contains("greater than zero"));
        assert!(parse_error("0d0h").contains("greater than zero"));
    }

    #[test]
    fn rejects_signs() {
        assert!(parse_error("-1d").contains("signs"));
        assert!(parse_error("+1d").contains("signs"));
        assert!(parse_error("1d-1h").contains("signs"));
    }

    #[test]
    fn rejects_unknown_units() {
        assert!(parse_error("5y").contains("unknown unit"));
        assert!(parse_error("5x").contains("'x'"));
    }

    #[test]
    fn rejects_unit_without_number() {
        assert!(parse_error("d").contains("no number"));
        assert!(parse_error("1d h").contains("no number"));
    }

    #[test]
    fn rejects_duplicate_units_ignoring_case() {
        assert!(parse_error("1d2d").contains("more than once"));
        assert!(parse_error("1m1M").contains("more than once"));
    }

    #[test]
    fn accepts_largest_value_that_fits() {
        let ms = parse_ok(&format!("{MAX_WEEKS}w"));
        assert_eq!(ms, MAX_WEEKS * WEEK_MS);
        assert!(ms > i64::MAX - WEEK_MS);
    }

    #[test]
    fn rejects_value_that_overflows() {
        let too_many_weeks = format!("{}w", MAX_WEEKS + 1);
        assert!(parse_error(&too_many_weeks).contains("too large"));
    }

    #[test]
    fn rejects_sum_that_overflows() {
        // About 3.3 days of headroom remain after MAX_WEEKS weeks, so 4 days overflows.
        assert!(parse_error(&format!("{MAX_WEEKS}w4d")).contains("too large"));
    }

    #[test]
    fn rejects_number_that_overflows_while_reading() {
        assert!(parse_error("99999999999999999999999s").contains("too large"));
    }

    #[test]
    fn formats_zero_and_negative_as_zero_seconds() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(-5_000), "0s");
        assert_eq!(format_duration(i64::MIN), "0s");
    }

    #[test]
    fn formats_below_one_second_as_zero_seconds() {
        assert_eq!(format_duration(999), "0s");
    }

    #[test]
    fn formats_single_unit() {
        assert_eq!(format_duration(45_000), "45s");
        assert_eq!(format_duration(2 * WEEK_MS), "2w");
        assert_eq!(format_duration(3 * HOUR_MS), "3h");
    }

    #[test]
    fn formats_two_units() {
        assert_eq!(format_duration(129_600_000), "1d 12h");
        assert_eq!(format_duration(330_000), "5m 30s");
        assert_eq!(format_duration(WEEK_MS + DAY_MS), "1w 1d");
    }

    #[test]
    fn truncates_to_two_largest_units() {
        assert_eq!(format_duration(parse_ok("1d12h30m")), "1d 12h");
        assert_eq!(format_duration(parse_ok("1w2d3h4m5s")), "1w 2d");
    }

    #[test]
    fn skips_zero_units() {
        assert_eq!(format_duration(parse_ok("1h5s")), "1h 5s");
        assert_eq!(format_duration(parse_ok("1w5s")), "1w 5s");
    }

    #[test]
    fn formats_largest_value_without_panicking() {
        let formatted = format_duration(i64::MAX);
        assert!(formatted.starts_with(&format!("{MAX_WEEKS}w")));
    }

    #[test]
    fn round_trip_for_values_with_at_most_two_units() {
        let values = [
            WEEK_MS,
            3 * WEEK_MS,
            DAY_MS,
            DAY_MS + 12 * HOUR_MS,
            5 * HOUR_MS,
            HOUR_MS + 5 * SECOND_MS,
            MINUTE_MS,
            5 * MINUTE_MS + 30 * SECOND_MS,
            45 * SECOND_MS,
            SECOND_MS,
        ];
        for value in values {
            let text = format_duration(value);
            assert_eq!(parse_ok(&text), value, "round trip failed for {text:?}");
        }
    }
}
