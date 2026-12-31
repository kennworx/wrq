use crate::UnixMillis;
use std::time::Duration;

#[test]
fn unix_millis_retains_the_legacy_integer_encoding() {
    for old in [0_u64, 1_767_225_600_999, u64::MAX] {
        let wire = serde_json::to_string(&old).unwrap();
        let timestamp: UnixMillis = serde_json::from_str(&wire).unwrap();
        assert_eq!(timestamp.as_millis(), old);
        assert_eq!(timestamp, UnixMillis::from_millis(old));
        assert_eq!(serde_json::to_string(&timestamp).unwrap(), wire);
    }
}

// r[verify api.utc-time]
#[test]
fn utc_text_round_trips_canonical_millisecond_timestamps() {
    for (millis, encoded) in [
        (0, "1970-01-01T00:00:00.000Z"),
        (1_767_225_600_999, "2026-01-01T00:00:00.999Z"),
        (253_402_300_799_999, "9999-12-31T23:59:59.999Z"),
    ] {
        let at = UnixMillis::from_millis(millis);
        assert_eq!(at.to_utc_text().as_deref(), Some(encoded));
        assert_eq!(UnixMillis::from_utc_text(encoded), Some(at));
    }
}

#[test]
fn utc_text_formats_signed_sql_timestamps() {
    assert_eq!(
        crate::format_utc_millis(-1).as_deref(),
        Some("1969-12-31T23:59:59.999Z")
    );
    assert_eq!(crate::format_utc_millis(i64::MIN), None);
}

// r[verify api.utc-time]
#[test]
fn utc_text_rejects_noncanonical_values() {
    for input in [
        "0",
        "1969-12-31T23:59:59.999Z",
        "2026-01-01T00:00:00Z",
        "2026-01-01T00:00:00.000+00:00",
        "2026-01-01T00:00:00.0001Z",
        "2016-12-31T23:59:60.000Z",
    ] {
        assert_eq!(UnixMillis::from_utc_text(input), None, "accepted {input}");
    }
    assert_eq!(UnixMillis::from_millis(u64::MAX).to_utc_text(), None);
}

#[test]
fn unix_millis_saturates_elapsed_time_when_the_clock_moves_backwards() {
    let earlier = UnixMillis::from_millis(10);
    let later = UnixMillis::from_millis(13);
    assert_eq!(
        later.saturating_duration_since(earlier),
        Duration::from_millis(3)
    );
    assert_eq!(earlier.saturating_duration_since(later), Duration::ZERO);
}

#[test]
fn unix_millis_subtracts_whole_milliseconds_and_clamps_at_epoch() {
    let timestamp = UnixMillis::from_millis(12);
    assert_eq!(
        timestamp
            .saturating_sub(Duration::from_micros(1_999))
            .as_millis(),
        11
    );
    assert_eq!(
        timestamp.saturating_sub(Duration::MAX),
        UnixMillis::default()
    );
}

#[test]
fn unix_millis_adds_whole_milliseconds_and_clamps() {
    let timestamp = UnixMillis::from_millis(12);
    assert_eq!(
        timestamp
            .saturating_add(Duration::from_micros(1_999))
            .as_millis(),
        13
    );
    assert_eq!(
        timestamp.saturating_add(Duration::MAX).as_millis(),
        u64::MAX
    );
    let near_limit = UnixMillis::from_millis(u64::MAX - 1);
    assert_eq!(
        near_limit
            .saturating_add(Duration::from_millis(2))
            .as_millis(),
        u64::MAX
    );
}
