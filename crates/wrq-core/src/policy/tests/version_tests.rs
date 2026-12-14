use super::{
    format_utc_stamp, is_runner_version, parse_utc_stamp, short_version, version_commit,
    version_order,
};

#[test]
fn runner_display_and_commit_extraction_follow_canonical_format() {
    let short = "4855e72";
    let stamp = "20261205T032347Z";
    assert_eq!(format_utc_stamp(1_796_441_027), stamp);
    assert_eq!(format_utc_stamp(u64::MAX), "99991231T235959Z");
    assert_eq!(parse_utc_stamp(stamp), Some(20_261_205_032_347));
    assert_eq!(
        parse_utc_stamp("20240229T000000Z"),
        Some(20_240_229_000_000)
    );
    assert_eq!(parse_utc_stamp("20260229T000000Z"), None);
    assert_eq!(parse_utc_stamp("20260431T000000Z"), None);
    assert_eq!(parse_utc_stamp("+0201216T+12345Z"), None);
    assert_eq!(parse_utc_stamp("20261305T032347Z"), None);
    assert_eq!(parse_utc_stamp("bad"), None);

    for (name, expected) in [
        (
            format!("0.1.0-{short}-{stamp}"),
            format!("0.1.0-{short}-{stamp}"),
        ),
        (
            format!("v0.1.0-{short}-{stamp}"),
            format!("0.1.0-{short}-{stamp}"),
        ),
        (format!("0.1.0-{short}"), format!("0.1.0-{short}")),
    ] {
        assert_eq!(short_version(&name), expected);
    }
    assert_eq!(version_commit(&format!("0.1.0-{short}")), Some(short));
    assert_eq!(
        version_commit(&format!("0.1.0-{short}-{stamp}")),
        Some(short)
    );
    assert_eq!(version_commit("0.1.0-100"), None);
    assert_eq!(version_commit("nightly-4855e72"), None);
    for name in ["nightly", "0.1.0-g123", &format!("nightly-{short}")] {
        assert_eq!(short_version(name), name);
    }
}

#[test]
fn runner_version_names_accept_short_shas_and_utc_stamps_only() {
    let short = "1234567";
    let stamp = "20261216T053610Z";
    for name in [
        "0.1.0".into(),
        "0.1.0-100".into(),
        format!("0.1.0-{short}"),
        format!("0.1.0-{short}-{stamp}"),
    ] {
        assert!(is_runner_version(&name), "{name}");
    }
    for name in [
        "0.1.0-",
        "0.1.0-g123",
        "0.1.0-g1234567890abcdef1234567890abcdef12345678",
        "0.1.0-1796441027-4855e72",
        "0.1.0-1234567-notadate",
        "../0.1.0",
        "0.1.0/other",
        "0.1.0-1-2",
    ] {
        assert!(!is_runner_version(name), "{name}");
    }
}

#[test]
fn commit_metadata_does_not_affect_runner_version_order() {
    let a = "0.1.0-1234567";
    let t1 = "0.1.0-1234567-20261216T053610Z";
    let t2 = "0.1.0-abcdef0-20261216T053611Z";
    assert_eq!(version_order(a), vec![0, 1, 0]);
    assert_eq!(version_order(t1), vec![0, 1, 0, 20_261_216_053_610]);
    assert!(version_order(a) < version_order(t1));
    assert!(version_order(t1) < version_order(t2));
    assert_eq!(version_order("legacy-1-2"), vec![1, 2]);
}
