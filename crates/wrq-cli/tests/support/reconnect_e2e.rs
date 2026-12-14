//! The real long-disconnection regression stays outside the gate.

// This checks the literal old 8–10 second windows; shortening it would lose that regression.
#[test]
#[ignore = "requires an 11-second coordinator outage"]
fn coordinator_down_longer_than_old_windows_still_resumes_logs() {
    super::reconnect_resumes_logs(true);
}
