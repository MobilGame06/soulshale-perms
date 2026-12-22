//! Durations as people type them: `1w2d`, `1d12h`, `30m`, `45s`.
//!
//! Contract (implemented by task T1.1):
//! * units: `w` = 7 days, `d`, `h`, `m` = minutes, `s`; case-insensitive; a plain number
//!   without a unit is an error; units may appear in any order but each at most once;
//! * `parse_duration` returns milliseconds, rejects empty input, zero, negative signs and
//!   overflow (an error, never a wrap);
//! * `format_duration` prints the two largest non-zero units, e.g. `1d 12h`, `5m 30s`,
//!   `45s`, and `0s` for zero.

use crate::error::PermsResult;

/// Parses `1d12h` style text into milliseconds.
pub fn parse_duration(_text: &str) -> PermsResult<i64> {
    todo!("T1.1")
}

/// Formats milliseconds for messages, two units at most.
pub fn format_duration(_ms: i64) -> String {
    todo!("T1.1")
}
