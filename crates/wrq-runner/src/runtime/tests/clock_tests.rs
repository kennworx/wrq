use std::time::Duration;

#[tokio::test(start_paused = true)]
async fn paused_tokio_time_advances_instant_and_epoch_ms() {
    let t0 = crate::clock::instant();
    let s0 = crate::clock::std_instant();
    let m0 = crate::clock::now_unix();
    assert_eq!(crate::clock::now_ms(), m0.as_millis());

    tokio::time::advance(Duration::from_secs(5)).await;
    crate::clock::sleep(Duration::from_millis(250)).await;

    let t1 = crate::clock::instant();
    let s1 = crate::clock::std_instant();
    let m1 = crate::clock::now_unix();

    assert!(t1.saturating_duration_since(t0) >= Duration::from_millis(5250));
    assert!(s1.saturating_duration_since(s0) >= Duration::from_millis(5250));
    assert!(m1.saturating_duration_since(m0) >= Duration::from_millis(5250));
    assert_eq!(crate::clock::now_ms(), m1.as_millis());
}

#[test]
fn off_runtime_advance_and_sleep_blocking_work() {
    let s0 = crate::clock::std_instant();
    let m0 = crate::clock::now_ms();
    crate::clock::record_off_runtime_advance(Duration::from_secs(3));
    let s1 = crate::clock::std_instant();
    let m1 = crate::clock::now_ms();
    assert!(s1.saturating_duration_since(s0) >= Duration::from_secs(3));
    assert!(m1.saturating_sub(m0) >= 3000);
    crate::clock::sleep_blocking(Duration::from_millis(1));
}
