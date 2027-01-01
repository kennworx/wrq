//! Schedule retries of service-level Docker reconciliation without sleeping in a service loop.
use anyhow::Result;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct DockerRetry(Option<Failure>);

struct Failure {
    since: Instant,
    count: usize,
    next: Instant,
}

impl DockerRetry {
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.delay(now).is_zero()
    }

    pub(crate) fn delay(&self, now: Instant) -> Duration {
        self.0.as_ref().map_or(Duration::ZERO, |failure| {
            failure.next.saturating_duration_since(now)
        })
    }

    pub(crate) fn failures(&self) -> Option<usize> {
        self.0.as_ref().map(|failure| failure.count)
    }

    /// `true` means the operation completed; `false` means retry after back-off.
    pub(crate) fn finish(&mut self, step: &str, result: Result<()>, now: Instant) -> Result<bool> {
        let Err(error) = result else {
            self.0 = None;
            return Ok(true);
        };
        if !is_docker(&error) {
            return Err(error);
        }
        let failure = self.0.get_or_insert(Failure {
            since: now,
            count: 0,
            next: now,
        });
        failure.count += 1;
        if now.duration_since(failure.since) >= Duration::from_mins(10) {
            return Err(error.context(format!(
                "{step}: Docker still failing after 10 minutes ({} failures)",
                failure.count
            )));
        }
        let delay = Duration::from_secs(1 << (failure.count - 1).min(4));
        failure.next = (now + delay).min(failure.since + Duration::from_mins(10));
        eprintln!(
            "wrq: {step}: Docker failure {}: {error:#}; retrying",
            failure.count
        );
        Ok(false)
    }
}

pub(crate) fn is_docker(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| matches!(cause.downcast_ref(), Some(wrq_runner::Error::Docker(_))))
}

#[cfg(test)]
#[path = "tests/docker_retry_tests.rs"]
mod tests;
