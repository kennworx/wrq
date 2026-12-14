//! Pool attribution for local starts and moves; remote moves use their placement record.

use crate::runner::{valid_id, Result, Runner};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Mutex, PoisonError},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SamplePool {
    Launch(&'static str),
    Moved(&'static str, u64),
    Remote(bool, u64),
}

impl SamplePool {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Launch(name) | Self::Moved(name, _) => name,
            Self::Remote(lent, _) => pool_name(lent),
        }
    }
}

pub(crate) fn pool_name(lent: bool) -> &'static str {
    if lent {
        "lent"
    } else {
        "tests"
    }
}

pub(crate) type SamplePools = Mutex<HashMap<String, Option<SamplePool>>>;

pub(crate) fn sample_pool(dir: &Path, pools: &SamplePools, id: &str) -> Option<SamplePool> {
    valid_id(id).ok()?;
    if let Some(placement) = Runner::remote_sample_pool(dir).ok()? {
        return placement;
    }
    pools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .copied()
        .flatten()
}

impl Runner {
    #[cfg(test)]
    pub(crate) fn sample_pool(&self, id: &str) -> Option<SamplePool> {
        sample_pool(&self.directory(id), &self.sampled.sample_pools, id)
    }

    /// Stop attributing samples before the engine move. A failed or partial move leaves the
    /// placement unknown. No telemetry write can prevent the engine operation.
    pub fn move_sample_pool(
        &self,
        id: &str,
        lent: bool,
        apply: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.sampled.set_pool(id, None);
        apply()?;
        let epoch = self
            .sampled
            .pool_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.sampled
            .set_pool(id, Some(SamplePool::Moved(pool_name(lent), epoch)));
        Ok(())
    }

    pub(crate) fn restore_launch_pool(&self, attempt: &crate::Attempt) {
        if attempt.launched_in_tests_pool {
            self.restore_tests_pool(&attempt.id, true);
        }
    }

    /// Restore a surviving attempt's confirmed tests placement without replacing any move
    /// observation (including an uncertain one). A recovered reclaim needs a fresh baseline.
    pub fn restore_tests_pool(&self, id: &str, at_launch: bool) {
        let pool = if at_launch {
            SamplePool::Launch("tests")
        } else {
            SamplePool::Moved("tests", u64::MAX)
        };
        self.sampled
            .sample_pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_owned())
            .or_insert(Some(pool));
    }

    pub(crate) fn keep_sample_pool(&self, id: &str, lent: bool) {
        self.sampled
            .set_pool(id, Some(SamplePool::Launch(pool_name(lent))));
    }
}
