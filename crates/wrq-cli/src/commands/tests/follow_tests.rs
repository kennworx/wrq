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

include!("follow_tests/attempt_replay.rs");
include!("follow_tests/progress_retry.rs");
include!("follow_tests/replay_pacing.rs");
include!("follow_tests/generated_replay.rs");
include!("follow_tests/streams_and_completion.rs");
