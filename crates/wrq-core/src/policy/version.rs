//! Identity, ordering and display for runner versions.
//!
//! Canonical format: `<semver>-<7hex>` or `<semver>-<7hex>-<YYYYMMDDTHHMMSSZ>`
//! (for example `0.1.0-09acdb4-20261216T053610Z`).

fn is_short_sha(part: &str) -> bool {
    part.len() == 7 && part.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_semver(part: &str) -> bool {
    let numeric = |p: &str| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u64>().is_ok()
    };
    part.split('.').count() == 3 && part.split('.').all(numeric)
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parse a compact UTC stamp (`YYYYMMDDTHHMMSSZ`) into a monotonically ordered integer
/// (`YYYYMMDDHHMMSS`).
#[must_use]
pub fn parse_utc_stamp(part: &str) -> Option<u64> {
    let bytes = part.as_bytes();
    if bytes.len() != 16
        || bytes[8] != b'T'
        || bytes[15] != b'Z'
        || !bytes[..8].iter().all(u8::is_ascii_digit)
        || !bytes[9..15].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let date: u64 = part.get(..8)?.parse().ok()?;
    let time: u64 = part.get(9..15)?.parse().ok()?;
    let year = date / 10_000;
    let month = (date / 100) % 100;
    let day = date % 100;
    let hour = time / 10_000;
    let minute = (time / 100) % 100;
    let second = time % 100;
    let max_day = days_in_month(year, month);
    ((1..=max_day).contains(&day) && hour < 24 && minute < 60 && second < 60)
        .then_some(date * 1_000_000 + time)
}

/// Format Unix seconds as a compact UTC stamp (`YYYYMMDDTHHMMSSZ`), clamped to year 9999.
#[must_use]
pub fn format_utc_stamp(secs: u64) -> String {
    const MAX_UTC_SECS: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z
    let secs = secs.min(MAX_UTC_SECS);
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    // Howard Hinnant's civil_from_days algorithm (UTC Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Split a runner version (without leading `v`) into `(semver, commit, utc_stamp)`.
fn split_parts(name: &str) -> Option<(&str, Option<&str>, Option<u64>)> {
    let mut parts = name.split('-');
    let base = parts.next()?;
    if !is_semver(base) {
        return None;
    }
    match (parts.next(), parts.next(), parts.next()) {
        (None, _, _) => Some((base, None, None)),
        (Some(commit), None, _) if is_short_sha(commit) => Some((base, Some(commit), None)),
        (Some(build), None, _)
            if !build.is_empty() && build.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some((base, None, Some(build.parse().ok()?)))
        }
        (Some(commit), Some(stamp), None) if is_short_sha(commit) => {
            Some((base, Some(commit), Some(parse_utc_stamp(stamp)?)))
        }
        _ => None,
    }
}

/// Extract the 7-character Git commit from a runner version string, if present.
#[must_use]
pub fn version_commit(version: &str) -> Option<&str> {
    let name = version.strip_prefix('v').unwrap_or(version);
    split_parts(name).and_then(|(_, commit, _)| commit)
}

/// Whether the name is a valid runner version (`X.Y.Z`, `X.Y.Z-<7hex>`, or
/// `X.Y.Z-<7hex>-<YYYYMMDDTHHMMSSZ>`). Safe to use as a path component.
#[must_use]
pub fn is_runner_version(name: &str) -> bool {
    split_parts(name).is_some()
}

/// Display label for a runner version (strips any leading `v`; unrecognized names stay verbatim).
#[must_use]
pub fn short_version(full: &str) -> std::borrow::Cow<'_, str> {
    let name = full.strip_prefix('v').unwrap_or(full);
    if split_parts(name).is_some() {
        name.into()
    } else {
        full.into()
    }
}

/// The numeric ordering key of a version (`[major, minor, patch]` plus optional timestamp/build),
/// ignoring the commit hash.
#[must_use]
pub fn version_order(version: &str) -> Vec<u64> {
    let name = version.strip_prefix('v').unwrap_or(version);
    if let Some((base, _, stamp)) = split_parts(name) {
        let mut out: Vec<u64> = base.split('.').filter_map(|p| p.parse().ok()).collect();
        if let Some(stamp) = stamp {
            out.push(stamp);
        }
        return out;
    }
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

#[cfg(test)]
#[path = "tests/version_tests.rs"]
mod tests;
