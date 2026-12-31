//! Load readings for a pool's current CPU IDs.
//! Drops incomplete or stale samples before averaging.

use crate::{CpuId, Ledger, UnixMillis};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

const MAX_SAMPLE_AGE: Duration = Duration::from_secs(5);

/// Known per-CPU busy percentages, averaged over ten and sixty seconds respectively.
pub type CpuLoads = BTreeMap<CpuId, [f64; 2]>;

/// Linux CPU busy percentages for a pool, independent of its jobs' declarations.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PoolLoad {
    /// Mean across the pool's CPUs over ten seconds.
    pub avg10: f64,
    /// Mean across the pool's CPUs over sixty seconds.
    pub avg60: f64,
    /// Highest ten-second average of any CPU in the pool.
    pub max_cpu_avg10: f64,
}

impl Ledger {
    /// Read the load of exactly these pool CPUs. One unknown CPU invalidates the pool reading.
    pub fn pool_load(&self, cpus: &[CpuId], now_ms: u64) -> Option<PoolLoad> {
        self.pool_load_at(cpus, UnixMillis::from_millis(now_ms))
    }

    pub(crate) fn pool_load_at(&self, cpus: &[CpuId], now: UnixMillis) -> Option<PoolLoad> {
        let (received, loads) = self.cpu_loads.as_ref()?;
        let age = now.saturating_duration_since(*received);
        if cpus.is_empty() || age > MAX_SAMPLE_AGE {
            return None;
        }
        let mut load = PoolLoad {
            avg10: 0.0,
            avg60: 0.0,
            max_cpu_avg10: 0.0,
        };
        for id in cpus {
            let &[avg10, avg60] = loads.get(id)?;
            load.avg10 += avg10;
            load.avg60 += avg60;
            load.max_cpu_avg10 = load.max_cpu_avg10.max(avg10);
        }
        let count = f64::from(u32::try_from(cpus.len()).ok()?);
        load.avg10 /= count;
        load.avg60 /= count;
        Some(load)
    }
}
