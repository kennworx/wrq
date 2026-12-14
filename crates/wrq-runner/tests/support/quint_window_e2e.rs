//! The real ten-second heartbeat and cap window cannot meet the gate's time limit.

#[test]
fn quint_pause_after_ten_second_heartbeat_and_resume() {
    super::quint_rows_pause_and_resume(true);
}
