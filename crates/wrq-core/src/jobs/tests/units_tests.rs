use crate::units::{parse_duration_secs, parse_memory_mib};

#[test]
fn memory_is_read_in_mib_and_gib() {
    assert_eq!(parse_memory_mib("512MiB"), Ok(512));
    assert_eq!(parse_memory_mib("20GiB"), Ok(20 * 1024));
}

#[test]
fn memory_without_a_known_unit_or_number_is_refused() {
    for bad in ["20", "20GB", "GiB", "", "1.5GiB", "-1GiB", " 20GiB"] {
        assert!(parse_memory_mib(bad).is_err(), "{bad:?} should be refused");
    }
}

#[test]
fn memory_that_overflows_is_refused() {
    parse_memory_mib("18446744073709551615GiB").unwrap_err();
}

#[test]
fn durations_are_read_in_seconds_minutes_and_hours() {
    assert_eq!(parse_duration_secs("90s"), Ok(90));
    assert_eq!(parse_duration_secs("30m"), Ok(1800));
    assert_eq!(parse_duration_secs("3h"), Ok(10800));
}

#[test]
fn a_duration_without_a_known_unit_or_number_is_refused() {
    for bad in ["30", "30d", "m", "", "1.5h"] {
        assert!(
            parse_duration_secs(bad).is_err(),
            "{bad:?} should be refused"
        );
    }
}

#[test]
fn a_duration_that_overflows_is_refused() {
    parse_duration_secs("18446744073709551615h").unwrap_err();
}

#[test]
fn the_error_names_the_value_and_the_units() {
    let message = parse_memory_mib("20GB").unwrap_err().to_string();
    assert_eq!(
        message,
        "`20GB` is not a memory size: write a whole number followed by `MiB` or `GiB`"
    );
}
