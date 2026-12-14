//! The two quantities a job file writes as text: a memory size and a timeout.
//!
//! Both are strict: a zero is refused, because Docker reads a memory limit of 0 as "no limit" and a
//! timeout of 0 would end a job before it starts, and neither is what a job file means.

use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;

/// A text that is not a memory size or a timeout.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UnitError {
    /// Not a memory size.
    #[error("`{0}` is not a memory size: write a whole number and a unit, such as `512m` or `8g`")]
    Memory(String),
    /// Not a timeout.
    #[error("`{0}` is not a timeout: write whole numbers and units s, m, h or d, such as `90s` or `1h30m`")]
    Timeout(String),
}

/// A memory size in bytes, written as a whole number and a unit (`b`, `k`, `m`, `g` or `t`, with an
/// optional `b` or `ib` after the letter, in either case). Units are powers of 1024, as Docker reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct Memory(u64);

impl Memory {
    /// The size in bytes.
    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// A size of `bytes`; a zero is the caller's to avoid, since Docker reads it as no limit.
    pub const fn from_bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    /// The sum of two sizes, which stops at the largest size there is rather than wrapping.
    pub const fn saturating_add(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }
}

impl FromStr for Memory {
    type Err = UnitError;

    fn from_str(text: &str) -> Result<Self, UnitError> {
        parse_memory(text.trim())
            .map(Self)
            .ok_or_else(|| UnitError::Memory(text.to_owned()))
    }
}

impl TryFrom<String> for Memory {
    type Error = UnitError;

    fn try_from(text: String) -> Result<Self, UnitError> {
        text.parse()
    }
}

/// A timeout, written as one or more whole numbers each followed by a unit: `s`, `m`, `h` or `d`
/// (`90s`, `30m`, `1h30m`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub struct Timeout(Duration);

impl Timeout {
    /// The timeout as a duration.
    pub const fn duration(self) -> Duration {
        self.0
    }
}

impl FromStr for Timeout {
    type Err = UnitError;

    fn from_str(text: &str) -> Result<Self, UnitError> {
        parse_timeout(text.trim())
            .map(Self)
            .ok_or_else(|| UnitError::Timeout(text.to_owned()))
    }
}

impl TryFrom<String> for Timeout {
    type Error = UnitError;

    fn try_from(text: String) -> Result<Self, UnitError> {
        text.parse()
    }
}

/// Split a leading run of digits off `text`, and read it as a number.
fn split_number(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, rest) = text.split_at(end);
    digits.parse().ok().map(|number| (number, rest))
}

fn parse_memory(text: &str) -> Option<u64> {
    let (number, unit) = split_number(text)?;
    let factor: u64 = match unit.to_ascii_lowercase().as_str() {
        "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    number.checked_mul(factor).filter(|bytes| *bytes > 0)
}

fn parse_timeout(text: &str) -> Option<Duration> {
    let mut rest = text;
    let mut seconds: u64 = 0;
    while !rest.is_empty() {
        let (number, after) = split_number(rest)?;
        let unit_end = after
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(after.len());
        let (unit, next) = after.split_at(unit_end);
        let factor: u64 = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86400,
            _ => return None,
        };
        seconds = seconds.checked_add(number.checked_mul(factor)?)?;
        rest = next;
    }
    (seconds > 0).then(|| Duration::from_secs(seconds))
}
