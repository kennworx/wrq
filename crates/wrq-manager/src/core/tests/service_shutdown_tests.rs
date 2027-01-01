use super::{low_level, mpsc, AtomicBool, ServiceShutdown};
use signal_hook::consts::SIGURG;
use std::sync::{atomic::Ordering, Arc};
use std::time::Duration;

#[test]
fn signal_wakes_after_stop_flag_and_unregistering_releases_the_waiter() {
    // Use a normally ignored signal rather than the test harness's own stop signals.
    let stop = Arc::new(AtomicBool::new(false));
    let flag = signal_hook::flag::register(SIGURG, Arc::clone(&stop)).unwrap();
    let shutdown = ServiceShutdown {
        flag: &stop,
        signals: &[SIGURG],
    };
    let (wake, receive) = mpsc::channel();
    let guard = shutdown.listen(wake).unwrap();
    low_level::raise(SIGURG).unwrap();
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(shutdown.flag.load(Ordering::Acquire));
    drop(guard);
    low_level::unregister(flag);

    let (wake, receive) = mpsc::channel();
    drop(shutdown.listen(wake).unwrap());
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(2)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}
