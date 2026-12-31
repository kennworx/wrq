//! Executes accepted peer attempts and retains their final reports.
//! Verifies archives, records bounded completion logs and releases confirmed stops.

use super::{
    attempt_key, checkpoint_key, completion_key, ensure, sha256_bytes, sha256_file,
    store_archive_bytes, ArchiveLimits, Attempt, CompleteReply, CompleteRequest, CompleteStatus,
    Context, EndpointId, Path, PathBuf, PeerBlobRegistry, PeerExecutorState, PeerKind, PeerOutcome,
    PeerState, Pool, Result, RetainedCompletion, StealPlaceholderStage, StealPlaceholderView,
    VerifiedBlob, PEER_CLOCK_STOP_BOUND_MS,
};
use std::time::Duration;
use wrq_core::UnixMillis;

fn held_grant_is_live(deadline: &str, now: UnixMillis) -> bool {
    UnixMillis::from_utc_text(deadline).is_some_and(|deadline| {
        now.saturating_add(Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS)) < deadline
    })
}

impl PeerExecutorState {
    /// Transition an accepted attempt to `Fetching` while its lease is live.
    pub fn begin_fetching(
        &mut self,
        owner: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> Result<()> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for archive fetch")?;
        ensure!(
            record.state == PeerState::Leased
                && held_grant_is_live(
                    &record.held_grant.expires_at,
                    UnixMillis::from_millis(now_ms)
                ),
            "cannot start archive fetch: lease is not live"
        );
        let ph = self
            .placeholders
            .get_mut(&record.placeholder_id)
            .context("missing steal placeholder for archive fetch")?;
        ensure!(
            ph.stage == StealPlaceholderStage::Accepted,
            "cannot begin fetching from placeholder stage {:?}",
            ph.stage
        );
        ph.stage = StealPlaceholderStage::Fetching;
        Ok(())
    }

    /// Transition a `Fetching` attempt to `Running` after archive hash verification succeeds.
    pub fn begin_running(
        &mut self,
        owner: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> Result<()> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for execution start")?;
        ensure!(
            record.state == PeerState::Leased
                && held_grant_is_live(
                    &record.held_grant.expires_at,
                    UnixMillis::from_millis(now_ms)
                ),
            "cannot start execution: lease expired or cancelled"
        );
        let ph = self
            .placeholders
            .get_mut(&record.placeholder_id)
            .context("missing steal placeholder for execution start")?;
        ensure!(
            ph.stage == StealPlaceholderStage::Fetching,
            "cannot begin running from placeholder stage {:?}",
            ph.stage
        );
        record.state = PeerState::Running;
        ph.stage = StealPlaceholderStage::Running;
        Ok(())
    }

    /// Verify and unpack a fetched self-sufficient job archive (`VerifiedBlob`) into `root`,
    /// returning the unpacked job tree ready for local container/Compose execution.
    pub fn unpack_verified_archive(
        root: &Path,
        blob: &VerifiedBlob,
        limits: ArchiveLimits,
    ) -> Result<PathBuf> {
        let bytes = std::fs::read(&blob.path)
            .with_context(|| format!("read verified archive {}", blob.path.display()))?;
        let actual_hash = sha256_bytes(&bytes);
        ensure!(
            actual_hash == blob.content_hash,
            "unpacked archive hash mismatch: expected {}, got {actual_hash}",
            blob.content_hash
        );
        store_archive_bytes(root, &bytes, limits)
    }

    /// Record pre-expiry execution completion after container cleanup is confirmed: releases the
    /// placeholder's local host ledger reservation, authorizes the owner to fetch the bounded
    /// final job log blob, and durably retains the `CompleteRequest` across disconnects/restarts.
    #[expect(
        clippy::too_many_arguments,
        reason = "records full terminal attempt facts, log blob path, and cleanup release atomically"
    )]
    pub fn finish_and_retain(
        &mut self,
        pool: &mut Pool,
        blob_registry: &PeerBlobRegistry,
        owner: EndpointId,
        attempt: &Attempt,
        outcome: PeerOutcome,
        exit_code: Option<i32>,
        log_blob_path: Option<&Path>,
        now_ms: u64,
    ) -> Result<CompleteRequest> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for completion")?;
        ensure!(
            matches!(record.state, PeerState::Running | PeerState::Cancelling)
                && held_grant_is_live(
                    &record.held_grant.expires_at,
                    UnixMillis::from_millis(now_ms)
                ),
            "cannot record pre-expiry completion after lease expiry"
        );
        let (log_blob_hash, log_blob_bytes) = match log_blob_path {
            Some(path) => {
                let (hash, len) = sha256_file(path)?;
                blob_registry.authorize_log(
                    owner,
                    &attempt.attempt_id,
                    &hash,
                    path.to_path_buf(),
                )?;
                (Some(hash), Some(len))
            }
            None => (None, None),
        };
        record.state = PeerState::Finished;
        record.outcome = Some(outcome.clone());
        let ph_id = record.placeholder_id.clone();
        let local_host = record.local_host.clone();
        let grant = record.held_grant.clone();
        let is_model_check = matches!(record.facts.kind, PeerKind::Tla | PeerKind::Quint);

        let _ = pool.release_steal_placeholder(&local_host, &ph_id);
        let entry_id = if let Some(ph) = self.placeholders.get_mut(&ph_id) {
            ph.stage = StealPlaceholderStage::Finished;
            Some(ph.entry_id.clone())
        } else {
            None
        };
        if is_model_check {
            if let Some(entry_id) = entry_id {
                let ck = checkpoint_key(&owner.to_string(), &entry_id);
                if outcome == PeerOutcome::Paused {
                    self.checkpoint_hosts.insert(ck, local_host);
                } else {
                    self.checkpoint_hosts.remove(&ck);
                }
            }
        }

        let request = CompleteRequest {
            attempt: attempt.clone(),
            grant,
            outcome,
            exit_code,
            log_blob_hash,
            log_blob_bytes,
        };
        self.retained_completions.insert(
            completion_key(owner, &attempt.attempt_id),
            RetainedCompletion {
                owner_id: owner.to_string(),
                request: request.clone(),
                log_blob_path: log_blob_path.map(Path::to_path_buf),
                finished_at_ms: now_ms,
            },
        );
        Ok(request)
    }

    /// Release a placeholder's host ledger reservation after stop and cleanup are confirmed on
    /// lease expiry, archive failure, or cancellation.
    pub fn confirm_stop_and_release(
        &mut self,
        pool: &mut Pool,
        owner: EndpointId,
        attempt: &Attempt,
    ) -> bool {
        let key = attempt_key(owner, attempt);
        let Some(record) = self.attempts.get_mut(&key) else {
            return false;
        };
        if !matches!(record.state, PeerState::Finished) {
            record.state = PeerState::Lost;
        }
        let ph_id = record.placeholder_id.clone();
        let local_host = record.local_host.clone();
        let _ = pool.release_steal_placeholder(&local_host, &ph_id);
        if let Some(ph) = self.placeholders.get_mut(&ph_id) {
            ph.stage = StealPlaceholderStage::Released;
        }
        true
    }

    /// Pending durably retained `complete` requests to push to `owner` on completion or reconnect.
    #[must_use]
    pub fn pending_completions_for(&self, owner: EndpointId) -> Vec<CompleteRequest> {
        let owner_str = owner.to_string();
        self.retained_completions
            .values()
            .filter(|c| c.owner_id == owner_str)
            .map(|c| c.request.clone())
            .collect()
    }

    /// Clear a retained completion and revoke its log blob grant after the owner replies
    /// `Accepted` or `Rejected`.
    pub fn acknowledge_completion(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        owner: EndpointId,
        attempt_id: &str,
        reply: &CompleteReply,
    ) -> bool {
        let _status: &CompleteStatus = &reply.status;
        blob_registry.revoke_log(attempt_id);
        self.retained_completions
            .remove(&completion_key(owner, attempt_id))
            .is_some()
    }

    /// Active steal placeholders (holding local capacity) formatted for `/api/v1/status` and UI.
    #[must_use]
    pub fn placeholder_views(&self) -> Vec<StealPlaceholderView> {
        self.placeholders
            .values()
            .filter(|ph| ph.stage.holds_capacity())
            .map(|ph| StealPlaceholderView {
                placeholder_id: ph.placeholder_id.clone(),
                peer_id: ph.peer_id.clone(),
                peer_name: ph.peer_name.clone(),
                project: ph.project.clone(),
                job_name: ph.job_name.clone(),
                branch: ph.branch.clone(),
                kind: match ph.kind {
                    PeerKind::Container => "container".into(),
                    PeerKind::Tla => "tla".into(),
                    PeerKind::Quint => "quint".into(),
                },
                host: ph.host.clone(),
                cpus: ph.cpus,
                memory_mib: ph.memory_mib,
                stage: ph.stage.as_str().to_owned(),
            })
            .collect()
    }
}
