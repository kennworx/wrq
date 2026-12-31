//! Owner-pushed peer queue sync, v1 leave-policy filtering, and receiver-side staleness cache (P1).
//!
//! Owners exchange read-only `policy` on connect/reconnect and proactively push filtered
//! `queue_sync` snapshots, incremental deltas, and periodic freshness heartbeats (no long-poll).
//! Receivers cache pushed entries and mark silent, gapped, or disconnected owners stale.

use crate::peer_link::PeerHandler;
use anyhow::{ensure, Context, Result};
use iroh_base::EndpointId;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use wrq_api::{
    peer::types::{
        Kind as PeerKind, PolicySummary, QueueSyncAck, QueueSyncEntry, QueueSyncKind, QueueSyncPush,
    },
    types::{PeerQueueEntry, PeerQueueView},
};
use wrq_core::UnixMillis;

/// Default wait threshold (seconds) before a local waiting job is exposed to allowlisted peers.
pub const DEFAULT_PEER_AFTER_SECS: u64 = 30;
/// Default silence duration (seconds) after which a peer's cached queue is marked stale.
pub const DEFAULT_PEER_QUEUE_STALE_SECS: u64 = 30;
/// Default per-job failure cap per peer before excluding that peer from re-stealing that job.
pub const DEFAULT_MAX_STEAL_FAILURES_PER_PEER: u32 = 1;

/// Timing and failure-cap settings for owner-pushed peer queue sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerQueueSyncConfig {
    /// Minimum wait age (seconds) before a waiting job is pushed to peers.
    pub peer_after_secs: u64,
    /// Maximum silence (seconds) before a receiver marks an owner's cached queue stale.
    pub peer_queue_stale_secs: u64,
    /// Per-job failure count that excludes a peer from stealing that job.
    pub max_steal_failures_per_peer: u32,
    /// Whether `tla` and `quint` model-check jobs may be offered to peers (P7; default false).
    pub allow_model_checks: bool,
}

impl Default for PeerQueueSyncConfig {
    fn default() -> Self {
        Self {
            peer_after_secs: DEFAULT_PEER_AFTER_SECS,
            peer_queue_stale_secs: DEFAULT_PEER_QUEUE_STALE_SECS,
            max_steal_failures_per_peer: DEFAULT_MAX_STEAL_FAILURES_PER_PEER,
            allow_model_checks: false,
        }
    }
}

fn sanitize_project_name(raw: &str) -> String {
    raw.split(['/', '\\'])
        .rev()
        .find(|segment| !segment.trim().is_empty())
        .map_or_else(String::new, |segment| segment.trim().to_owned())
}

/// Format a canonical project display string (`<forge_url>/<repo_path>`), stripping any URL
/// credentials, query, fragment, or `.git` suffix. Falls back to the bare project name (final
/// path segment only, never a local worktree path) when no valid HTTP(S) forge remote exists.
#[must_use]
pub fn canonical_project_display(
    forge_base_url: Option<&str>,
    repository: Option<&str>,
    fallback_project: &str,
) -> String {
    let (Some(base), Some(repo)) = (forge_base_url, repository) else {
        return sanitize_project_name(fallback_project);
    };
    let trimmed = repo.trim().trim_matches('/');
    let repo_clean = trimmed
        .strip_suffix(".git")
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    if repo_clean.is_empty() {
        return sanitize_project_name(fallback_project);
    }
    let Ok(mut parsed) = url::Url::parse(base.trim()) else {
        return sanitize_project_name(fallback_project);
    };
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return sanitize_project_name(fallback_project);
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    let origin = parsed.as_str().trim_end_matches('/');
    format!("{origin}/{repo_clean}")
}

/// Deterministic opaque per-peer entry identity (16 lowercase hex chars; reveals no job ID or path).
#[must_use]
pub fn opaque_entry_id(peer_id: EndpointId, job_id: &str) -> String {
    let digest = wrq_core::sha256(format!("{peer_id}:{job_id}").as_bytes());
    digest.chars().take(16).collect()
}

/// Owner-side waiting job summary evaluated against the v1 leave policy and each peer's `policy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerQueueCandidate {
    /// Local coordinator job ID (used only to derive the opaque per-peer `entry_id`).
    pub job_id: String,
    /// Canonical forge URL + full project path, or bare local project name.
    pub project: String,
    /// Display job name from the job declaration.
    pub job_name: String,
    /// Optional git branch display name.
    pub branch: Option<String>,
    /// Job kind (`Container`, `Tla`, or `Quint`).
    pub kind: PeerKind,
    /// Target platform (e.g. `"linux/amd64"`).
    pub platform: String,
    /// Required logical CPUs.
    pub cpus: u32,
    /// Required memory in MiB.
    pub memory_mib: u64,
    /// Job timeout cap in seconds.
    pub timeout_secs: u64,
    /// Coarse wait age in seconds.
    pub wait_secs: u64,
    /// Whether this job originated from a CI forge.
    pub is_forge: bool,
    /// Whether this job requires privileged execution.
    pub privileged: bool,
    /// Whether this job requires host-local outputs, scratch, or the tools volume.
    pub requires_host_local: bool,
    /// Whether this job is pinned to a specific local host.
    pub pinned: bool,
    /// Whether this job is individually held.
    pub held: bool,
}

#[derive(Debug, Default)]
struct PeerPublishState {
    policy: Option<PolicySummary>,
    next_seq: u64,
    published: BTreeMap<String, QueueSyncEntry>,
    needs_snapshot: bool,
}

/// Owner-side state that filters stealable waiting jobs per peer and emits snapshots, deltas, and
/// freshness heartbeats.
#[derive(Debug, Default)]
pub struct PeerQueuePublisher {
    config: PeerQueueSyncConfig,
    peers: BTreeMap<EndpointId, PeerPublishState>,
    failures: BTreeMap<(String, EndpointId), u32>,
    pinned_peers: BTreeMap<String, EndpointId>,
}

impl PeerQueuePublisher {
    /// Create a publisher with the given timing and per-peer failure limits.
    #[must_use]
    pub fn new(config: PeerQueueSyncConfig) -> Self {
        Self {
            config,
            peers: BTreeMap::new(),
            failures: BTreeMap::new(),
            pinned_peers: BTreeMap::new(),
        }
    }

    /// Record a peer's read-only `policy` on connect or reconnect and schedule a full snapshot.
    pub fn set_peer_policy(&mut self, peer: EndpointId, policy: PolicySummary) {
        let state = self.peers.entry(peer).or_default();
        state.policy = Some(policy);
        state.needs_snapshot = true;
    }

    /// Mark a peer as needing a fresh full snapshot on its next push (e.g. after reconnect).
    pub fn request_snapshot(&mut self, peer: EndpointId) {
        let state = self.peers.entry(peer).or_default();
        state.needs_snapshot = true;
    }

    /// Increment the per-job steal failure counter for `peer`.
    pub fn record_peer_failure(&mut self, job_id: &str, peer: EndpointId) {
        let count = self.failures.entry((job_id.to_owned(), peer)).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Configured minimum wait age (seconds) before a waiting job may be stolen by peers.
    #[must_use]
    pub const fn peer_after_secs(&self) -> u64 {
        self.config.peer_after_secs
    }

    /// Whether `kind` is allowed to leave this owner site under the current publisher config.
    #[must_use]
    pub const fn allows_kind(&self, kind: &PeerKind) -> bool {
        match kind {
            PeerKind::Container => true,
            PeerKind::Tla | PeerKind::Quint => self.config.allow_model_checks,
        }
    }

    /// Pin a checkpointed model-check job to `peer` so only that peer sees it on resume.
    pub fn pin_job_to_peer(&mut self, job_id: &str, peer: EndpointId) {
        self.pinned_peers.insert(job_id.to_owned(), peer);
    }

    /// Clear any peer checkpoint pin for `job_id` once it settles.
    pub fn unpin_job(&mut self, job_id: &str) {
        self.pinned_peers.remove(job_id);
    }

    /// Return the pinned peer for `job_id`, if its checkpoint lives on a specific peer site.
    #[must_use]
    pub fn pinned_peer(&self, job_id: &str) -> Option<EndpointId> {
        self.pinned_peers.get(job_id).copied()
    }

    /// Whether `peer` is still below `max_steal_failures_per_peer` for `job_id`.
    #[must_use]
    pub fn peer_can_steal_job(&self, job_id: &str, peer: EndpointId) -> bool {
        self.failures
            .get(&(job_id.to_owned(), peer))
            .copied()
            .unwrap_or(0)
            < self.config.max_steal_failures_per_peer
    }

    /// Drop retained per-peer failure counters once a job has settled or been removed.
    pub fn clear_job_failures(&mut self, job_id: &str) {
        self.failures.retain(|(id, _), _| id != job_id);
    }

    /// Process a receiver's `QueueSyncAck`, scheduling a full snapshot if the receiver requested
    /// one or reported a different `applied_seq` than the last sequence pushed to it.
    pub fn apply_ack(&mut self, peer: EndpointId, ack: &QueueSyncAck) {
        let seq_mismatch = self
            .peers
            .get(&peer)
            .is_some_and(|state| state.next_seq != ack.applied_seq);
        if ack.needs_snapshot || seq_mismatch {
            self.request_snapshot(peer);
        }
    }

    /// Build the next `QueueSyncPush` (`Snapshot`, `Delta`, or `Heartbeat`) for `peer`.
    /// Returns `None` if `peer`'s policy has not been exchanged yet.
    pub fn build_push(
        &mut self,
        peer: EndpointId,
        candidates: &[OwnerQueueCandidate],
        queue_held: bool,
    ) -> Option<QueueSyncPush> {
        let state = self.peers.get_mut(&peer)?;
        let policy = state.policy.as_ref()?;

        let mut next_entries = BTreeMap::new();
        if !queue_held {
            for candidate in candidates {
                let pinned_to_this_peer = self.pinned_peers.get(&candidate.job_id) == Some(&peer);
                if self
                    .pinned_peers
                    .get(&candidate.job_id)
                    .is_some_and(|pinned| *pinned != peer)
                {
                    continue;
                }
                let fail_count = self
                    .failures
                    .get(&(candidate.job_id.clone(), peer))
                    .copied()
                    .unwrap_or(0);
                if !eligible_for_peer(
                    candidate,
                    policy,
                    &self.config,
                    fail_count,
                    pinned_to_this_peer,
                ) {
                    continue;
                }
                let entry_id = opaque_entry_id(peer, &candidate.job_id);
                next_entries.insert(
                    entry_id.clone(),
                    QueueSyncEntry {
                        entry_id,
                        project: candidate.project.clone(),
                        job_name: candidate.job_name.clone(),
                        branch: candidate.branch.clone(),
                        kind: candidate.kind.clone(),
                        platform: candidate.platform.clone(),
                        cpus: candidate.cpus,
                        memory_mib: candidate.memory_mib,
                        timeout_secs: candidate.timeout_secs,
                        wait_secs: candidate.wait_secs,
                    },
                );
            }
        }

        state.next_seq = state.next_seq.saturating_add(1);
        let seq = state.next_seq;

        if state.needs_snapshot {
            state.needs_snapshot = false;
            let entries: Vec<QueueSyncEntry> = next_entries.values().cloned().collect();
            state.published = next_entries;
            return Some(QueueSyncPush {
                seq,
                kind: QueueSyncKind::Snapshot,
                entries,
                removed_entry_ids: Vec::new(),
            });
        }

        let removed_entry_ids: Vec<String> = state
            .published
            .keys()
            .filter(|id| !next_entries.contains_key(*id))
            .cloned()
            .collect();
        let changed_entries: Vec<QueueSyncEntry> = next_entries
            .iter()
            .filter(|(id, entry)| {
                state
                    .published
                    .get(*id)
                    .is_none_or(|prev| !same_entry_shape(prev, entry))
            })
            .map(|(_, entry)| entry.clone())
            .collect();

        state.published = next_entries;

        if removed_entry_ids.is_empty() && changed_entries.is_empty() {
            Some(QueueSyncPush {
                seq,
                kind: QueueSyncKind::Heartbeat,
                entries: Vec::new(),
                removed_entry_ids: Vec::new(),
            })
        } else {
            Some(QueueSyncPush {
                seq,
                kind: QueueSyncKind::Delta,
                entries: changed_entries,
                removed_entry_ids,
            })
        }
    }
}

fn same_entry_shape(a: &QueueSyncEntry, b: &QueueSyncEntry) -> bool {
    a.entry_id == b.entry_id
        && a.project == b.project
        && a.job_name == b.job_name
        && a.branch == b.branch
        && a.kind == b.kind
        && a.platform == b.platform
        && a.cpus == b.cpus
        && a.memory_mib == b.memory_mib
        && a.timeout_secs == b.timeout_secs
}

fn eligible_for_peer(
    candidate: &OwnerQueueCandidate,
    policy: &PolicySummary,
    config: &PeerQueueSyncConfig,
    peer_failures: u32,
    pinned_to_this_peer: bool,
) -> bool {
    let kind_allowed = match candidate.kind {
        PeerKind::Container => true,
        PeerKind::Tla | PeerKind::Quint => config.allow_model_checks,
    };
    let wait_age = Duration::from_secs(candidate.wait_secs);
    let minimum_wait = Duration::from_secs(config.peer_after_secs);
    kind_allowed
        && !candidate.privileged
        && !candidate.requires_host_local
        && !candidate.pinned
        && !candidate.held
        && (pinned_to_this_peer || wait_age >= minimum_wait)
        && (pinned_to_this_peer || peer_failures < config.max_steal_failures_per_peer)
        && policy.kinds.contains(&candidate.kind)
        && policy.platforms.contains(&candidate.platform)
        && candidate.cpus <= policy.max_cpus
        && candidate.memory_mib <= policy.max_memory_mib
        && (!candidate.is_forge || policy.forge_jobs)
}

#[derive(Clone, Debug)]
struct CachedPeerQueue {
    peer_id: EndpointId,
    peer_name: String,
    last_seq: u64,
    last_fresh: UnixMillis,
    stale: bool,
    entries: BTreeMap<String, QueueSyncEntry>,
}

/// Receiver-side read-only cache of owner-pushed peer queues with sequence-gap and staleness
/// tracking.
#[derive(Debug, Default)]
pub struct PeerQueueCache {
    queues: BTreeMap<EndpointId, CachedPeerQueue>,
}

impl PeerQueueCache {
    /// Apply an inbound `QueueSyncPush` from `peer_id` at `now_ms` and return the `QueueSyncAck`.
    pub fn apply_push(
        &mut self,
        peer_id: EndpointId,
        peer_name: &str,
        push: QueueSyncPush,
        now_ms: u64,
    ) -> QueueSyncAck {
        let now = UnixMillis::from_millis(now_ms);
        let entry = self
            .queues
            .entry(peer_id)
            .or_insert_with(|| CachedPeerQueue {
                peer_id,
                peer_name: peer_name.to_owned(),
                last_seq: 0,
                last_fresh: UnixMillis::default(),
                stale: true,
                entries: BTreeMap::new(),
            });
        entry.peer_name = peer_name.to_owned();

        match push.kind {
            QueueSyncKind::Snapshot => {
                if push.seq == 0 {
                    entry.stale = true;
                    return QueueSyncAck {
                        applied_seq: entry.last_seq,
                        needs_snapshot: true,
                    };
                }
                if !entry.stale && push.seq <= entry.last_seq {
                    return QueueSyncAck {
                        applied_seq: entry.last_seq,
                        needs_snapshot: false,
                    };
                }
                entry.entries = push
                    .entries
                    .into_iter()
                    .map(|item| (item.entry_id.clone(), item))
                    .collect();
                entry.last_seq = push.seq;
                entry.last_fresh = now;
                entry.stale = false;
                QueueSyncAck {
                    applied_seq: push.seq,
                    needs_snapshot: false,
                }
            }
            QueueSyncKind::Delta => {
                if entry.stale
                    || entry.last_seq == 0
                    || Some(push.seq) != entry.last_seq.checked_add(1)
                {
                    entry.stale = true;
                    return QueueSyncAck {
                        applied_seq: entry.last_seq,
                        needs_snapshot: true,
                    };
                }
                for removed in push.removed_entry_ids {
                    entry.entries.remove(&removed);
                }
                for item in push.entries {
                    entry.entries.insert(item.entry_id.clone(), item);
                }
                entry.last_seq = push.seq;
                entry.last_fresh = now;
                QueueSyncAck {
                    applied_seq: push.seq,
                    needs_snapshot: false,
                }
            }
            QueueSyncKind::Heartbeat => {
                if entry.stale
                    || entry.last_seq == 0
                    || Some(push.seq) != entry.last_seq.checked_add(1)
                {
                    entry.stale = true;
                    return QueueSyncAck {
                        applied_seq: entry.last_seq,
                        needs_snapshot: true,
                    };
                }
                entry.last_seq = push.seq;
                entry.last_fresh = now;
                QueueSyncAck {
                    applied_seq: push.seq,
                    needs_snapshot: false,
                }
            }
        }
    }

    /// Mark any cached peer queue whose last push/heartbeat is at least `stale_secs` old (or whose
    /// timestamp is ahead of `now_ms` due to a backward clock jump) as stale.
    pub fn expire_stale(&mut self, now_ms: u64, stale_secs: u64) {
        let now = UnixMillis::from_millis(now_ms);
        let limit = stale_after(stale_secs);
        for queue in self.queues.values_mut() {
            if !queue.stale && is_stale_timestamp(queue.last_fresh, now, limit) {
                queue.stale = true;
            }
        }
    }

    /// Mark `peer_id`'s cached queue stale immediately when its link drops.
    pub fn mark_disconnected(&mut self, peer_id: EndpointId) {
        if let Some(queue) = self.queues.get_mut(&peer_id) {
            queue.stale = true;
        }
    }

    /// Build read-only views for `wrq hosts` and the Web UI, computing live staleness at `now_ms`.
    #[must_use]
    pub fn views(&self, now_ms: u64, stale_secs: u64) -> Vec<PeerQueueView> {
        let now = UnixMillis::from_millis(now_ms);
        let limit = stale_after(stale_secs);
        let mut out: Vec<PeerQueueView> = self
            .queues
            .values()
            .map(|queue| {
                let stale = queue.stale || is_stale_timestamp(queue.last_fresh, now, limit);
                let entries = queue
                    .entries
                    .values()
                    .map(|item| PeerQueueEntry {
                        entry_id: item.entry_id.clone(),
                        project: item.project.clone(),
                        job_name: item.job_name.clone(),
                        branch: item.branch.clone(),
                        kind: peer_kind_str(&item.kind).to_owned(),
                        platform: item.platform.clone(),
                        cpus: item.cpus,
                        memory_mib: item.memory_mib,
                        timeout_secs: item.timeout_secs,
                        wait_secs: item.wait_secs,
                    })
                    .collect();
                PeerQueueView {
                    peer_id: queue.peer_id.to_string(),
                    peer_name: queue.peer_name.clone(),
                    stale,
                    last_fresh_ms: queue.last_fresh.as_millis(),
                    entries,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            a.peer_name
                .cmp(&b.peer_name)
                .then(a.peer_id.cmp(&b.peer_id))
        });
        out
    }
}

fn stale_after(stale_secs: u64) -> Duration {
    // Preserve the numeric boundary's saturation at the largest possible timestamp age.
    Duration::from_secs(stale_secs).min(Duration::from_millis(u64::MAX))
}

fn is_stale_timestamp(last_fresh: UnixMillis, now: UnixMillis, limit: Duration) -> bool {
    now < last_fresh || now.saturating_duration_since(last_fresh) >= limit
}

const fn peer_kind_str(kind: &PeerKind) -> &'static str {
    match kind {
        PeerKind::Container => "container",
        PeerKind::Tla => "tla",
        PeerKind::Quint => "quint",
    }
}

/// Read-only P1 [`PeerHandler`] serving coarse per-caller `policy` and caching owner-pushed
/// `queue_sync` updates without claiming or offering any job.
pub struct ReadOnlyPeerHandler {
    policies: BTreeMap<EndpointId, PolicySummary>,
    peer_names: BTreeMap<EndpointId, String>,
    cache: Arc<Mutex<PeerQueueCache>>,
    now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl ReadOnlyPeerHandler {
    /// Create a read-only peer handler with per-caller coarse policies, display names, shared
    /// cache, and clock function.
    pub fn new(
        policies: BTreeMap<EndpointId, PolicySummary>,
        peer_names: BTreeMap<EndpointId, String>,
        cache: Arc<Mutex<PeerQueueCache>>,
        now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            policies,
            peer_names,
            cache,
            now_ms,
        }
    }
}

impl PeerHandler for ReadOnlyPeerHandler {
    fn policy(&self, caller: EndpointId) -> Result<PolicySummary> {
        self.policies
            .get(&caller)
            .cloned()
            .with_context(|| format!("no peer policy configured for {caller}"))
    }

    fn queue_sync(&self, caller: EndpointId, push: QueueSyncPush) -> Result<QueueSyncAck> {
        ensure!(
            self.policies.contains_key(&caller),
            "no peer policy configured for {caller}"
        );
        let name = self
            .peer_names
            .get(&caller)
            .cloned()
            .unwrap_or_else(|| caller.to_string());
        let now = (self.now_ms)();
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.apply_push(caller, &name, push, now))
    }
}
