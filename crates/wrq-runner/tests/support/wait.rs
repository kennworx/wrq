//! Waits for the Docker tests that follow the host: poll the observable condition up to a generous
//! ceiling instead of giving up on a short fixed timeout, and on failure name what was awaited and
//! what was last seen. A gate on a loaded host takes minutes where a quiet one takes seconds.
use std::time::{Duration, Instant};

/// How long a Docker-backed test waits for one condition before it calls it a fault.
pub const CEILING: Duration = Duration::from_secs(120);

/// A clock the wait can read and sleep on, so a test can run a 60 s wait in no time.
pub trait Clock {
    /// Time since the wait began.
    fn elapsed(&self) -> Duration;
    /// Sleep for one polling step.
    fn pause(&self, step: Duration);
}

/// The real clock.
pub struct Wall(Instant);

impl Wall {
    pub fn start() -> Self {
        Self(Instant::now())
    }
}

impl Clock for Wall {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn pause(&self, step: Duration) {
        wrq_runner::clock::sleep_blocking(step);
    }
}

/// Call `check` until it answers `Ok`, or `ceiling` has passed. `Err` carries what the check saw.
/// The failure names `what` and the last thing seen.
pub fn until<T>(
    clock: &impl Clock,
    what: &str,
    ceiling: Duration,
    mut check: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    loop {
        let seen = match check() {
            Ok(value) => return Ok(value),
            Err(seen) => seen,
        };
        if clock.elapsed() >= ceiling {
            return Err(format!(
                "gave up after {}s waiting for {what}; last seen: {seen}",
                ceiling.as_secs()
            ));
        }
        clock.pause(Duration::from_millis(30));
    }
}

/// [`until`] on the real clock with the [`CEILING`]; a timeout fails the test.
#[expect(
    clippy::panic,
    reason = "a test wait that runs out is the test failing"
)]
pub fn patiently<T>(what: &str, check: impl FnMut() -> Result<T, String>) -> T {
    until(&Wall::start(), what, CEILING, check).unwrap_or_else(|failure| panic!("{failure}"))
}

/// Treat `docker stats` giving up (what a busy daemon does to `docker stats --no-stream`) as
/// "not yet" and any other error as a real fault, which fails the test at once.
/// (No wrq call is a `docker stats`; the fake_stats tests keep this rule honest.)
pub fn busy_host<T, E: std::fmt::Display>(result: Result<T, E>) -> Result<T, String> {
    result.map_err(|error| {
        let text = error.to_string();
        if text.contains("docker stats") {
            text
        } else {
            fault(&text)
        }
    })
}

#[expect(
    clippy::panic,
    reason = "a fault that is not a busy host fails the test"
)]
fn fault(text: &str) -> ! {
    panic!("{text}")
}
