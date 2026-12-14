//! The two units a host config (and later the job file) writes: memory as `20GiB` and a duration as
//! `30m`. Whole numbers only, so a value reads the same everywhere and nothing rounds.

/// A value that is not a whole number followed by a known unit.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{text}` is not {what}: write a whole number followed by {units}")]
pub struct UnitError {
    text: String,
    what: &'static str,
    units: &'static str,
}

/// Parse a memory size such as `512MiB` or `20GiB` into MiB.
pub fn parse_memory_mib(text: &str) -> Result<u64, UnitError> {
    let error = || UnitError {
        text: text.to_owned(),
        what: "a memory size",
        units: "`MiB` or `GiB`",
    };
    let (number, unit) = split_number(text).ok_or_else(error)?;
    let factor = match unit {
        "MiB" => 1,
        "GiB" => 1024,
        _ => return Err(error()),
    };
    number.checked_mul(factor).ok_or_else(error)
}

/// Parse a duration such as `90s`, `30m` or `3h` into seconds.
pub fn parse_duration_secs(text: &str) -> Result<u64, UnitError> {
    let error = || UnitError {
        text: text.to_owned(),
        what: "a duration",
        units: "`s`, `m` or `h`",
    };
    let (number, unit) = split_number(text).ok_or_else(error)?;
    let factor = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(error()),
    };
    number.checked_mul(factor).ok_or_else(error)
}

/// Split a leading run of digits off `text`; `None` when there is none or it overflows.
fn split_number(text: &str) -> Option<(u64, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(end);
    Some((digits.parse().ok()?, unit))
}
