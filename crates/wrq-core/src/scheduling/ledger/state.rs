//! Initial host ledger state.
//! Constructs an empty queue with no observed load or running reservations.

use super::{HostConfig, Ledger};
use crate::UnixMillis;
use std::collections::BTreeMap;
use std::time::Duration;

impl Ledger {
    /// An empty ledger for a host.
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            waiting: Vec::new(),
            running: Vec::new(),
            frozen: Vec::new(),
            next_seq: 0,
            memory_holds: BTreeMap::new(),
            reservation_now: UnixMillis::default(),
            cpu_queue_since: BTreeMap::new(),
            cpu_reserved: None,
            queue_hold: None,
            deploy_hold: None,
            deploy_hold_limit_minutes: None,
            disk: Vec::new(),
            image_report: None,
            disk_writes: None,
            state_volume: None,
            cpu_pressure: None,
            cpu_loads: None,
            brake_holding: false,
            lent_brake_holding: false,
            load_at: UnixMillis::from_millis(0),
            pool_starts: std::collections::BTreeMap::new(),
            pool_granted_at: BTreeMap::new(),
            start_confirm_deadlines: BTreeMap::new(),
            ramp_starts_before_reclaim: BTreeMap::new(),
            tests_reclaimed_at: BTreeMap::new(),
            direct_lent_starts: std::collections::BTreeSet::new(),
            load_freeze_order: std::collections::BTreeMap::new(),
            tests_entry_order: std::collections::BTreeMap::new(),
            no_freeze_ready: false,
            load_transition_sample: None,
            load_sample_end: None,
            load_demand: std::collections::BTreeMap::new(),
            load_profiles: std::collections::BTreeMap::new(),
            brake_seen: std::collections::BTreeSet::new(),
            brake_held: Duration::ZERO,
            brake_held_admissions: 0,
            last_overbooked_ms: None,
            last_lent_overbooked_ms: None,
            overbooked_admissions: 0,
            overbooked: Duration::ZERO,
            overbooked_since: None,
            topology: None,
            rounding_notices: std::collections::BTreeMap::new(),
            counted_cpu: std::collections::BTreeMap::new(),
            cpu_profiles: std::collections::BTreeMap::new(),
            counted_memory: std::collections::BTreeMap::new(),
            reclaims: 0,
            failed_reclaims: 0,
            freezes: 0,
            reclaim_notes: std::collections::BTreeMap::new(),
        }
    }
}
