use super::lease_grace_ms;

#[test]
fn service_lease_grace_preserves_configured_seconds_and_saturates_milliseconds() {
    std::env::remove_var("WRQ_RECONNECT_SECS");
    assert_eq!(lease_grace_ms().unwrap(), 660_000);
    for (seconds, millis) in [(0, 0), (17, 17_000), (u64::MAX, u64::MAX)] {
        std::env::set_var("WRQ_RECONNECT_SECS", seconds.to_string());
        assert_eq!(lease_grace_ms().unwrap(), millis);
    }
    std::env::set_var("WRQ_RECONNECT_SECS", "1.5");
    assert_eq!(
        lease_grace_ms().unwrap_err().to_string(),
        "WRQ_RECONNECT_SECS must be an unsigned integer"
    );
    std::env::remove_var("WRQ_RECONNECT_SECS");
}
