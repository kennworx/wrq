//! Pool host registration, draining, and active reservations.
//! Preserves manager-owned policy when runner facts are refreshed.

use super::{JobKind, Pool, PoolHost};

impl Pool {
    /// Number of jobs currently running or starting across all hosts in the pool.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.hosts
            .values()
            .map(|host| host.ledger.running().len())
            .sum::<usize>()
            + self.pending_starts.len()
    }

    /// Mark `host` as draining: it stops receiving new placements even when answering, while
    /// running attempts finish normally. Returns false if `host` is not in the pool.
    pub fn start_drain(&mut self, host: &str) -> bool {
        if !self.hosts.contains_key(host) {
            return false;
        }
        self.draining.insert(host.to_owned());
        true
    }

    /// Cancel draining on `host` so it can accept new placements again when available.
    pub fn cancel_drain(&mut self, host: &str) -> bool {
        self.draining.remove(host)
    }

    /// Whether `host` is currently draining.
    #[must_use]
    pub fn is_draining(&self, host: &str) -> bool {
        self.draining.contains(host)
    }

    /// Whether `host` is present, available, and not draining.
    #[must_use]
    pub fn host_accepts_placements(&self, host: &str) -> bool {
        self.hosts
            .get(host)
            .is_some_and(|entry| entry.available && !self.draining.contains(host))
    }

    /// Whether `host` still owns active attempts, unsettled placements, or pinned model work.
    #[must_use]
    pub fn host_has_active_work(&self, host: &str) -> bool {
        let has_attempt = self.hosts.get(host).is_some_and(|entry| {
            !entry.ledger.running().is_empty() || entry.ledger.frozen().next().is_some()
        });
        let has_pending_pin = self
            .pending_starts
            .values()
            .any(|(job, _)| job.pinned.as_deref() == Some(host));
        let has_pinned_model = self.waiting.iter().any(|job| {
            job.request.kind != JobKind::Container && job.pinned.as_deref() == Some(host)
        });
        has_attempt || has_pending_pin || self.has_retired_placement(host) || has_pinned_model
    }

    /// Dynamically register a runner host, or update its config/availability on reconnect.
    pub fn register_or_update_host(&mut self, mut host: PoolHost) {
        if let Some(existing) = self.hosts.get_mut(&host.name) {
            let mut config = host.ledger.config().clone();
            // The manager owns forge configs, secrets, auth, and coordinator policies;
            // a runner update cannot override them.
            let existing_cfg = existing.ledger.config();
            config.forges.clone_from(&existing_cfg.forges);
            config.critical.clone_from(&existing_cfg.critical);
            config.auth.clone_from(&existing_cfg.auth);
            config.placement.clone_from(&existing_cfg.placement);
            config
                .manager_credential_file
                .clone_from(&existing_cfg.manager_credential_file);
            config.update.clone_from(&existing_cfg.update);
            config.admit_by_load.warmup_secs = existing_cfg.admit_by_load.warmup_secs;
            existing.ledger.reload(config);
            existing.platform = host.platform;
            existing.kinds = host.kinds;
            existing.available = true;
        } else {
            let mut config = host.ledger.config().clone();
            config.forges.clear();
            config.critical = crate::CriticalPolicy::default();
            config.auth = None;
            config.placement = crate::PlacementPolicy::default();
            config.manager_credential_file = None;
            config.update = None;
            host.ledger.reload(config);
            self.hosts.insert(host.name.clone(), host);
        }
    }
}
