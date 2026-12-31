use super::{follow_job, Chunk, Cursor, ReplayClient};
use anyhow::Result;
use std::collections::VecDeque;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

struct ProgressClock {
    start: std::time::Instant,
    elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
}
impl super::Sleeper for ProgressClock {
    fn now(&self) -> std::time::Instant {
        self.start + self.elapsed.get()
    }
    fn sleep(&mut self, duration: Duration) {
        self.elapsed.set(self.elapsed.get() + duration);
    }
}

#[tokio::test(start_paused = true)]
async fn follower_clock_advances_with_tokio_time() {
    use super::Sleeper;

    let sleep = |_: Duration| {};
    let started = sleep.now();
    tokio::time::advance(Duration::from_secs(10)).await;
    assert_eq!(sleep.now().duration_since(started), Duration::from_secs(10));
}

include!("follow_tests/attempt_replay.rs");
include!("follow_tests/progress_retry.rs");
include!("follow_tests/replay_pacing.rs");
include!("follow_tests/generated_replay.rs");
include!("follow_tests/streams_and_completion.rs");
