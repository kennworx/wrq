use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Encoded(#[serde(with = "crate::policy::duration_text")] Duration);

// r[verify api.duration]
#[test]
fn duration_text_uses_exact_units() {
    for (duration, json) in [
        (Duration::ZERO, "\"0s\""),
        (Duration::from_nanos(1), "\"1ns\""),
        (Duration::from_micros(1), "\"1us\""),
        (Duration::from_millis(250), "\"250ms\""),
        (Duration::from_secs(30), "\"30s\""),
        (Duration::from_secs(60), "\"1m\""),
        (Duration::from_hours(1), "\"1h\""),
        (Duration::from_hours(24), "\"1d\""),
    ] {
        let encoded = Encoded(duration);
        assert_eq!(serde_json::to_string(&encoded).unwrap(), json);
        assert_eq!(serde_json::from_str::<Encoded>(json).unwrap(), encoded);
    }
    let encoded = Encoded(Duration::MAX);
    let json = serde_json::to_string(&encoded).unwrap();
    assert_eq!(serde_json::from_str::<Encoded>(&json).unwrap(), encoded);
}

// r[verify api.duration]
#[test]
fn duration_text_rejects_unitless_and_out_of_range_values() {
    for input in [
        "30",
        "\"30\"",
        "\"-1s\"",
        "\"18446744073709551616s\"",
        "\"340282366920938463463374607431768211455s\"",
    ] {
        assert!(
            serde_json::from_str::<Encoded>(input).is_err(),
            "accepted {input}"
        );
    }
}

#[test]
fn millisecond_fields_reject_precision_loss_and_overflow() {
    use crate::duration_text::millis;
    use serde_json::json;

    assert_eq!(
        millis::deserialize(json!("18446744073709551615ms")).unwrap(),
        u64::MAX
    );
    for text in ["1us", "1000001ns", "18446744073709551616ms"] {
        let error = millis::deserialize(json!(text)).unwrap_err();
        assert!(error.to_string().contains("whole-millisecond"), "{error}");
    }
}

#[test]
fn a_disk_write_window_with_invalid_units_is_not_an_absent_window() {
    use crate::DiskWriteReading;
    use serde_json::json;

    let reading = |window| {
        serde_json::from_value::<DiskWriteReading>(json!({"device": "sda", "window": window}))
    };
    assert_eq!(reading(json!(null)).unwrap().window, None);
    assert_eq!(
        reading(json!("1ns")).unwrap().window,
        Some(Duration::from_nanos(1))
    );
    let error = reading(json!("24")).unwrap_err();
    assert!(error.to_string().contains("explicit unit"), "{error}");
}
