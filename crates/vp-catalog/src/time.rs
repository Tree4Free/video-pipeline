//! Timestamps are stored as RFC 3339 text in UTC with milliseconds, so they sort
//! lexicographically.

use chrono::{DateTime, SecondsFormat, Utc};

/// Formats a timestamp for storage.
pub fn fmt(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Current time, formatted for storage.
pub fn now() -> String {
    fmt(Utc::now())
}

/// Parses a stored timestamp.
pub fn parse(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_ordering() {
        let a = Utc::now();
        let b = a + chrono::Duration::milliseconds(5);
        let (fa, fb) = (fmt(a), fmt(b));
        assert!(fa < fb);
        assert_eq!(parse(&fa).unwrap().timestamp_millis(), a.timestamp_millis());
    }
}
