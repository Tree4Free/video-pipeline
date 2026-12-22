//! Date helpers for scripts. Times are RFC 3339 texts in UTC.

use std::fmt::Write;

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

pub fn fmt(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// RFC 3339, RFC 2822, ISO dates with or without a time, and unix timestamps in seconds.
/// Without a time zone the time is UTC.
pub fn parse(text: &str) -> Option<DateTime<Utc>> {
    let s = text.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s).or_else(|_| DateTime::parse_from_rfc2822(s)) {
        return Some(t.with_timezone(&Utc));
    }
    for f in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(t) = NaiveDateTime::parse_from_str(s, f) {
            return Some(Utc.from_utc_datetime(&t));
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?));
    }
    from_unix(s.parse().ok()?)
}

pub fn from_unix(seconds: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(seconds, 0).single()
}

/// Formats with a strftime pattern; `None` if the time or the pattern is invalid.
pub fn format(text: &str, pattern: &str) -> Option<String> {
    let mut out = String::new();
    // `to_string` would panic on an invalid pattern.
    write!(out, "{}", parse(text)?.format(pattern)).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        for (text, expected) in [
            ("2024-01-02T03:04:05+01:00", "2024-01-02T02:04:05Z"),
            ("Tue, 1 Jul 2003 10:52:37 +0200", "2003-07-01T08:52:37Z"),
            ("2024-05-06", "2024-05-06T00:00:00Z"),
            ("2024-05-06 07:08", "2024-05-06T07:08:00Z"),
            ("1700000000", "2023-11-14T22:13:20Z"),
        ] {
            assert_eq!(parse(text).map(fmt).as_deref(), Some(expected));
        }
        assert_eq!(parse("whenever"), None);
        assert_eq!(
            format("2024-05-06", "%d.%m.%Y").as_deref(),
            Some("06.05.2024")
        );
        assert_eq!(format("2024-05-06", "%!"), None);
    }
}
