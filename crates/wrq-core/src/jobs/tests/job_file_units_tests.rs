use std::time::Duration;

use crate::job_file_units::{Memory, Timeout, UnitError};

fn memory(text: &str) -> Result<u64, UnitError> {
    text.parse::<Memory>().map(Memory::bytes)
}

fn timeout(text: &str) -> Result<Duration, UnitError> {
    text.parse::<Timeout>().map(Timeout::duration)
}

#[test]
fn memory_units_are_powers_of_1024() {
    assert_eq!(memory("7b"), Ok(7));
    assert_eq!(memory("2k"), Ok(2048));
    assert_eq!(memory("512m"), Ok(512 << 20));
    assert_eq!(memory("8g"), Ok(8 << 30));
    assert_eq!(memory("1t"), Ok(1 << 40));
}

#[test]
fn memory_accepts_the_long_spellings_in_either_case() {
    assert_eq!(memory("8GiB"), Ok(8 << 30));
    assert_eq!(memory("8gb"), Ok(8 << 30));
    assert_eq!(memory("64MIB"), Ok(64 << 20));
    assert_eq!(memory("3kb"), Ok(3 << 10));
    assert_eq!(memory(" 4g "), Ok(4 << 30));
}

#[test]
fn memory_refuses_what_is_not_a_size() {
    for bad in [
        "",
        "g",
        "8",
        "8x",
        "8 g",
        "-8g",
        "1.5g",
        "0g",
        "0b",
        "99999999999t",
    ] {
        assert_eq!(memory(bad), Err(UnitError::Memory(bad.into())), "{bad:?}");
    }
}

#[test]
fn the_memory_error_says_how_to_write_one() {
    let message = memory("lots").unwrap_err().to_string();
    assert!(message.contains("`lots`"), "{message}");
    assert!(message.contains("`8g`"), "{message}");
}

#[test]
fn memory_sums_without_wrapping() {
    let big: Memory = "8t".parse().unwrap();
    let small: Memory = "1g".parse().unwrap();
    assert_eq!(small.saturating_add(small).bytes(), 2 << 30);
    let huge = Memory::try_from(format!("{}b", u64::MAX)).unwrap();
    assert_eq!(huge.saturating_add(big).bytes(), u64::MAX);
}

#[test]
fn a_timeout_is_a_sum_of_numbers_with_units() {
    assert_eq!(timeout("90s"), Ok(Duration::from_secs(90)));
    assert_eq!(timeout("30m"), Ok(Duration::from_mins(30)));
    assert_eq!(timeout("2h"), Ok(Duration::from_hours(2)));
    assert_eq!(timeout("1d"), Ok(Duration::from_hours(24)));
    assert_eq!(timeout("1h30m"), Ok(Duration::from_mins(90)));
    assert_eq!(timeout(" 5m "), Ok(Duration::from_mins(5)));
}

#[test]
fn a_timeout_refuses_what_is_not_one() {
    for bad in [
        "",
        "m",
        "10",
        "10x",
        "1h 30m",
        "0s",
        "0m0s",
        "1.5h",
        "-1m",
        "1h30",
        "99999999999999999999d",
        "18446744073709551615d",
    ] {
        assert_eq!(timeout(bad), Err(UnitError::Timeout(bad.into())), "{bad:?}");
    }
}

#[test]
fn a_timeout_sum_that_overflows_is_refused() {
    assert_eq!(
        timeout("18446744073709551615s1s"),
        Err(UnitError::Timeout("18446744073709551615s1s".into()))
    );
}

#[test]
fn units_read_from_toml_strings() {
    #[derive(serde::Deserialize)]
    struct Holder {
        memory: Memory,
        timeout: Timeout,
    }
    let holder: Holder = toml::from_str("memory = \"2g\"\ntimeout = \"3m\"").unwrap();
    assert_eq!(holder.memory.bytes(), 2 << 30);
    assert_eq!(holder.timeout.duration(), Duration::from_secs(180));
    assert!(toml::from_str::<Holder>("memory = \"2\"\ntimeout = \"3m\"").is_err());
}
