use super::*;
use std::{sync::mpsc, thread, time::Duration};

#[test]
fn log_publication_does_not_wait_for_a_registrar() {
    let (ready, mut wake) = tokio::sync::mpsc::channel(1);
    let path = PathBuf::from("log-publication-test");
    watch_log(path.clone(), 2, &ready);
    let guard = REGISTER.lock().unwrap();
    let (finished, done) = mpsc::channel();
    let publisher = thread::spawn(move || {
        publish_log(&path, 2);
        finished.send(()).unwrap();
    });
    let before_release = done.recv_timeout(Duration::from_millis(300));
    drop(guard);
    publisher.join().unwrap();
    assert_eq!(
        before_release,
        Ok(()),
        "writer waited for a replay registrar"
    );
    assert_eq!(wake.try_recv(), Ok(()));
}
