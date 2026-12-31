//! Durable UTC Unix timestamps at millisecond resolution.
//! Numeric conversions are explicit so epoch timestamps cannot be mistaken for durations.

use chrono::{Datelike, SecondsFormat};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A UTC Unix timestamp in milliseconds, suitable for storage and exchange with other processes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixMillis(u64);

impl UnixMillis {
    /// Wrap an existing Unix timestamp expressed in milliseconds.
    #[must_use]
    pub const fn from_millis(value: u64) -> Self {
        Self(value)
    }

    /// Return milliseconds since the Unix epoch for a numeric boundary.
    #[must_use]
    pub const fn as_millis(self) -> u64 {
        self.0
    }

    /// Encode a UTC timestamp as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
    /// Values after year 9999 have no representation in this format.
    #[must_use]
    pub fn to_utc_text(self) -> Option<String> {
        format_utc_millis(i64::try_from(self.0).ok()?)
    }

    /// Parse the canonical UTC timestamp form, without offsets, leap seconds, or rounding.
    #[must_use]
    pub fn from_utc_text(text: &str) -> Option<Self> {
        let time = chrono::DateTime::parse_from_rfc3339(text).ok()?;
        let millis = Self(u64::try_from(time.timestamp_millis()).ok()?);
        (millis.to_utc_text()?.as_str() == text).then_some(millis)
    }

    /// Advance by whole milliseconds, clamping to the largest representable timestamp.
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_add(millis))
    }

    /// Go back by whole milliseconds, clamping at the Unix epoch.
    #[must_use]
    pub fn saturating_sub(self, duration: Duration) -> Self {
        let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        Self(self.0.saturating_sub(millis))
    }

    /// Return the time since `earlier`, or zero if the wall clock moved backwards.
    #[must_use]
    pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
        Duration::from_millis(self.0.saturating_sub(earlier.0))
    }
}

/// Encode a signed Unix millisecond value (for example, from a SQL timestamp) as UTC text.
/// Only four-digit years can be encoded.
#[must_use]
pub fn format_utc_millis(millis: i64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp_millis(millis)?;
    (0..=9999)
        .contains(&at.year())
        .then(|| at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// Serde support for RFC 3339 UTC timestamps at millisecond resolution.
pub mod utc_text {
    use super::{Deserialize, UnixMillis};
    use serde::{Deserializer, Serializer};

    /// Write a canonical UTC string, rejecting out-of-range timestamps.
    pub fn serialize<S: Serializer>(at: &UnixMillis, output: S) -> Result<S::Ok, S::Error> {
        let text = at
            .to_utc_text()
            .ok_or_else(|| serde::ser::Error::custom("timestamp is outside the UTC text range"))?;
        output.serialize_str(&text)
    }

    /// Read a canonical UTC string; numeric values are not accepted.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<UnixMillis, D::Error> {
        let text = String::deserialize(input)?;
        UnixMillis::from_utc_text(&text).ok_or_else(|| {
            serde::de::Error::custom("expected a UTC timestamp in YYYY-MM-DDTHH:MM:SS.mmmZ form")
        })
    }
}

/// Encode raw Unix milliseconds as canonical UTC text at a boundary.
pub mod utc_millis {
    use super::{utc_text, UnixMillis};
    use serde::{Deserializer, Serializer};

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes the field by reference"
    )]
    /// Write a canonical UTC string.
    pub fn serialize<S: Serializer>(value: &u64, output: S) -> Result<S::Ok, S::Error> {
        utc_text::serialize(&UnixMillis::from_millis(*value), output)
    }

    /// Read a canonical UTC string.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
        utc_text::deserialize(input).map(UnixMillis::as_millis)
    }
    /// Encode optional raw Unix milliseconds as UTC text or null.
    pub mod optional {
        use super::super::{optional_utc_text, UnixMillis};
        use serde::{Deserializer, Serializer};

        #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
        /// Write UTC text or null.
        pub fn serialize<S: Serializer>(value: &Option<u64>, output: S) -> Result<S::Ok, S::Error> {
            optional_utc_text::serialize(&value.map(UnixMillis::from_millis), output)
        }

        /// Read UTC text or null without accepting a numeric timestamp.
        pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
            optional_utc_text::deserialize(input).map(|value| value.map(UnixMillis::as_millis))
        }
    }
}

/// Serde support for an optional canonical UTC timestamp.
pub mod optional_utc_text {
    use super::{Deserialize, Serialize, UnixMillis};
    use serde::{Deserializer, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(transparent)]
    struct UtcText(#[serde(with = "super::utc_text")] UnixMillis);

    /// Write a UTC string or `null`.
    pub fn serialize<S: Serializer>(at: &Option<UnixMillis>, output: S) -> Result<S::Ok, S::Error> {
        at.map(UtcText).serialize(output)
    }

    /// Read a UTC string or `null`; numeric values are rejected.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<UnixMillis>, D::Error> {
        Ok(Option::<UtcText>::deserialize(input)?.map(|at| at.0))
    }
}
