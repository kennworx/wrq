//! Encode durations as text with an explicit unit at serialization boundaries.
//! Keep arithmetic in `Duration` and reject numeric inputs without a unit.

use serde::{Deserialize, Deserializer, Serializer};
use std::time::Duration;

const UNITS: [(&str, u128); 7] = [
    ("d", 86_400_000_000_000),
    ("h", 3_600_000_000_000),
    ("m", 60_000_000_000),
    ("s", 1_000_000_000),
    ("ms", 1_000_000),
    ("us", 1_000),
    ("ns", 1),
];

/// Serialize a duration as a string with an explicit unit and no rounding.
pub fn serialize<S: Serializer>(value: &Duration, output: S) -> Result<S::Ok, S::Error> {
    output.serialize_str(&format(*value))
}

/// Format a duration using the largest unit that represents it without rounding.
#[must_use]
pub fn format(value: Duration) -> String {
    let nanos = value.as_nanos();
    if nanos == 0 {
        "0s".to_owned()
    } else {
        UNITS
            .iter()
            .find_map(|&(unit, scale)| {
                nanos
                    .is_multiple_of(scale)
                    .then(|| format!("{}{unit}", nanos / scale))
            })
            .unwrap_or_else(|| format!("{nanos}ns"))
    }
}

/// Reject unitless values and durations outside the representable range.
pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Duration, D::Error> {
    parse(&String::deserialize(input)?).ok_or_else(|| {
        serde::de::Error::custom("expected a whole number followed by d, h, m, s, ms, us or ns")
    })
}

/// Read a duration with an explicit unit, or return `None` for invalid input.
#[must_use]
pub fn parse(text: &str) -> Option<Duration> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let count = number.parse::<u128>().ok()?;
    let (_, scale) = UNITS.iter().find(|&&(name, _)| name == unit)?;
    let nanos = count.checked_mul(*scale)?;
    let seconds = (nanos / 1_000_000_000).try_into().ok()?;
    let subsec = (nanos % 1_000_000_000).try_into().ok()?;
    Some(Duration::new(seconds, subsec))
}

/// Read a duration that fits in whole milliseconds, without rounding.
#[must_use]
pub fn parse_millis(text: &str) -> Option<u64> {
    let duration = parse(text)?;
    if !duration.subsec_nanos().is_multiple_of(1_000_000) {
        return None;
    }
    duration.as_millis().try_into().ok()
}

/// Encode whole-millisecond durations with explicit units.
pub mod millis {
    use super::{parse_millis, Deserialize, Deserializer, Duration, Serializer};

    /// Write a duration string.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes the field by reference"
    )]
    pub fn serialize<S: Serializer>(value: &u64, output: S) -> Result<S::Ok, S::Error> {
        super::serialize(&Duration::from_millis(*value), output)
    }

    /// Read a duration string without rounding.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
        let text = String::deserialize(input)?;
        parse_millis(&text).ok_or_else(|| {
            serde::de::Error::custom("expected a whole-millisecond duration with units")
        })
    }
}

/// Encode optional whole-millisecond durations with explicit units.
pub mod optional_millis {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize, Serialize)]
    #[serde(transparent)]
    struct Text(#[serde(with = "super::millis")] u64);

    /// Write a duration string or null.
    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub fn serialize<S: Serializer>(value: &Option<u64>, output: S) -> Result<S::Ok, S::Error> {
        value.map(Text).serialize(output)
    }

    /// Read a duration string or null without rounding.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
        Ok(Option::<Text>::deserialize(input)?.map(|value| value.0))
    }
}

pub(crate) mod seconds {
    use super::{Deserialize, Deserializer, Duration, Serializer};

    #[derive(Deserialize, serde::Serialize)]
    #[serde(transparent)]
    pub(crate) struct Text(#[serde(with = "self")] pub(crate) u64);

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes the field by reference"
    )]
    pub(crate) fn serialize<S: Serializer>(value: &u64, output: S) -> Result<S::Ok, S::Error> {
        super::serialize(&Duration::from_secs(*value), output)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
        let duration = super::deserialize(input)?;
        if duration.subsec_nanos() != 0 {
            return Err(serde::de::Error::custom(
                "duration must be a whole number of seconds",
            ));
        }
        Ok(duration.as_secs())
    }
}

/// Encode optional whole-second durations as strings with explicit units.
pub mod optional_seconds {
    use super::{seconds::Text, Deserialize, Deserializer, Serializer};
    use serde::Serialize as _;

    /// Write a duration string or null.
    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub fn serialize<S: Serializer>(value: &Option<u64>, output: S) -> Result<S::Ok, S::Error> {
        value.map(Text).serialize(output)
    }

    /// Read a duration string or null without rounding.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
        Ok(Option::<Text>::deserialize(input)?.map(|value| value.0))
    }
}

pub(crate) mod seconds_u32 {
    use super::{Deserializer, Serializer};

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes the field by reference"
    )]
    pub(crate) fn serialize<S: Serializer>(value: &u32, output: S) -> Result<S::Ok, S::Error> {
        super::seconds::serialize(&u64::from(*value), output)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<u32, D::Error> {
        super::seconds::deserialize(input)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

pub(crate) mod nonzero_seconds {
    use super::{Deserialize, Deserializer, Serializer};
    use std::num::NonZeroU32;

    #[derive(Deserialize)]
    #[serde(transparent)]
    pub(crate) struct Text(#[serde(deserialize_with = "deserialize")] pub(crate) NonZeroU32);

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde passes the field by reference"
    )]
    pub(crate) fn serialize<S: Serializer>(
        value: &NonZeroU32,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        super::seconds_u32::serialize(&value.get(), output)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<NonZeroU32, D::Error> {
        NonZeroU32::new(super::seconds_u32::deserialize(input)?)
            .ok_or_else(|| serde::de::Error::custom("duration must be above zero"))
    }
}

pub(crate) mod optional {
    use super::{Deserialize, Deserializer, Duration, Serializer};

    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub(crate) fn serialize<S: Serializer>(
        value: &Option<Duration>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(duration) => output.serialize_some(&super::format(*duration)),
            None => output.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<Duration>, D::Error> {
        Option::<String>::deserialize(input)?
            .map(|text| {
                super::parse(&text).ok_or_else(|| {
                    serde::de::Error::custom("expected a duration with an explicit unit")
                })
            })
            .transpose()
    }
}
