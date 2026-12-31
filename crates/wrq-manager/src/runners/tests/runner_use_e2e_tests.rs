//! The idle CPU measurement needs its real 15-second observation window.

/// The real 15-second idle CPU window is the assertion, so it cannot meet the gate's 10-second limit.
#[test]
fn a_service_with_1337_ended_jobs_and_3_running_stays_under_100_mib_anonymous_and_3_percent_cpu() {
    super::idle_service_window();
}
