use super::{container, Rig, RunnerClient, RunnerReply, RunnerRequest};
use crate::runner_transport::{RunnerFault, PLACEMENT_LAUNCH, PLACEMENT_PREPARE, PLACEMENT_RENEW};
use anyhow::{bail, ensure, Context, Result};
use std::sync::{Arc, Mutex};
use wrq_core::JobContact;
use wrq_runner::{Outcome, Phase};

#[derive(Default)]
struct PeerState {
    instance: Option<String>,
    ready: bool,
    refuses_start: bool,
    silent: bool,
    drop_renewal: bool,
    ended: bool,
    cleanup_pending: bool,
    stop_ms: Option<u64>,
    old: bool,
    missing_handoff: bool,
    missing_successors: bool,
    prepared_id: Option<String>,
    prepared: bool,
    drop_prepare_reply: bool,
    drop_launch_reply: bool,
    drop_launch_request: bool,
    cold: bool,
    journal: Option<std::path::PathBuf>,
    timed_out_at: Option<u64>,
    frozen: bool,
    history_expired: bool,
    deadline: Option<u64>,
    timeout_ms: u64,
    calls: Vec<RunnerRequest>,
}

#[derive(Default)]
struct Peer(Mutex<PeerState>);

impl RunnerClient for Peer {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let mut state = self.0.lock().unwrap();
        if request.verb == PLACEMENT_LAUNCH && std::mem::take(&mut state.drop_launch_request) {
            bail!("launch request lost before delivery");
        }
        state.calls.push(request.clone());
        if state.silent {
            bail!("runner transport unavailable");
        }
        let mut reply = RunnerReply {
            host: Some("0".into()),
            instance: state.instance.clone(),
            placement_lease: request.verb == "runner-info" && state.ready,
            placement_settlement: request.verb == "runner-info" && state.ready && !state.old,
            placement_prepare_launch: request.verb == "runner-info" && !state.missing_handoff,
            placement_successors: request.verb == "runner-info" && !state.missing_successors,
            ..RunnerReply::default()
        };
        match request.verb.as_str() {
            PLACEMENT_PREPARE => {
                assert_eq!(request.expected_host.as_deref(), Some("0"));
                assert_eq!(request.placement_prepare_instance, state.instance);
                assert!(request.placement_grant.is_none());
                if state.prepared_id.as_ref() != Some(&request.id) {
                    state.prepared_id = Some(request.id.clone());
                    state.deadline = None;
                    state.ended = false;
                }
                state.prepared = true;
                if state.drop_prepare_reply {
                    bail!("prepare reply lost");
                }
            }
            PLACEMENT_LAUNCH | PLACEMENT_RENEW => {
                assert_eq!(request.expected_host.as_deref(), Some("0"));
                let grant = request.placement_grant.as_ref().unwrap();
                assert_eq!(Some(&grant.instance), state.instance.as_ref());
                if state.refuses_start || !state.ready {
                    return Err(RunnerFault {
                        message: "placement expiry enforcer is not ready".into(),
                        safe_to_release: false,
                        start_refused: false,
                        host: reply.host,
                        instance: reply.instance,
                        engine_stalled_secs: None,
                    }
                    .into());
                }
                if state.drop_renewal && request.verb == PLACEMENT_RENEW {
                    bail!("renewal lost in transport");
                }
                if request.verb == PLACEMENT_LAUNCH {
                    use crate::Store as _;
                    assert!(state.prepared, "launch before prepare");
                    let path = state.journal.as_ref().context("missing journal path")?;
                    let stored = crate::SqliteStore::open(path)?
                        .load()?
                        .context("missing journal")?;
                    let issued = stored
                        .jobs
                        .values()
                        .find(|job| job.attempt_id() == request.id)
                        .context("launch for an unknown attempt")?
                        .placement_lease
                        .as_ref()
                        .context("launch carried an unjournaled grant")?;
                    ensure!(
                        issued.grant.deadline_ms == grant.deadline_ms,
                        "launch grant differs from journal"
                    );
                    if state.cold {
                        state.ended = true;
                        state.stop_ms = Some(70_000);
                    }
                }
                state.deadline = Some(grant.deadline_ms);
                if request.verb == PLACEMENT_LAUNCH && std::mem::take(&mut state.drop_launch_reply)
                {
                    bail!("launch reply lost");
                }
            }
            "runner-cancel" if state.prepared && state.deadline.is_none() => {
                let mut attempt = crate::pool_service_tests::ended_attempt();
                attempt.id.clone_from(&request.id);
                attempt.host = "0".into();
                attempt.started_ms = 0;
                attempt.cleaned = true;
                attempt.outcome = Some(Outcome::Cancelled);
                let mut record = serde_json::to_value(attempt)?;
                record["placement_preparation"] = "Prepared".into();
                reply.attempt = Some(serde_json::from_value(record)?);
                return Ok(reply);
            }
            "runner-recover" if request.placement_cleanup.is_some() => {
                reply.placement_cleaned = state.ended;
                if state.prepared && state.deadline.is_none() {
                    assert_eq!(
                        request.placement_cleanup.as_ref().unwrap().deadline_ms,
                        1_200_000
                    );
                    state.prepared = false;
                    reply.placement_cleaned = true;
                }
                return Ok(reply);
            }
            _ => {}
        }
        if matches!(
            request.verb.as_str(),
            PLACEMENT_PREPARE
                | PLACEMENT_LAUNCH
                | "runner-start"
                | "runner-poll"
                | "runner-recover"
                | "runner-unfreeze"
        ) {
            let mut attempt = crate::pool_service_tests::ended_attempt();
            attempt.id.clone_from(&request.id);
            attempt.host = "0".into();
            attempt.started_ms = 0;
            attempt.timeout_ms = state.timeout_ms;
            attempt.cleaned = state.ended && !state.cleanup_pending;
            attempt.frozen = state.frozen;
            if let Some(ended) = state.timed_out_at {
                attempt.outcome = Some(Outcome::Timeout);
                attempt.ended_ms = Some(ended);
            }
            if state.prepared && state.deadline.is_none() && state.ended {
                attempt.outcome = Some(Outcome::Error("image pull failed".into()));
            } else if state.prepared && state.deadline.is_none() {
                reply.placement_prepared = true;
                attempt.phase = Phase::Queued;
                attempt.outcome = None;
                attempt.ended_ms = None;
            } else if !state.ended {
                attempt.phase = Phase::Running;
                attempt.outcome = None;
                attempt.ended_ms = None;
            }
            reply.attempt = Some(attempt);
        }
        reply.expired = request.settled_history && state.history_expired;
        reply.placement_deadline_ms = state.deadline;
        reply.placement_stop_ms = state.deadline.and(state.stop_ms).filter(|_| state.ended);
        Ok(reply)
    }
}

fn rig(instance: Option<&str>, ready: bool) -> (Rig, Arc<Peer>) {
    lease_rig(instance, ready, container("job"))
}

fn lease_rig(
    instance: Option<&str>,
    ready: bool,
    submission: crate::Submission,
) -> (Rig, Arc<Peer>) {
    let mut rig = Rig::new(&["linux/amd64"]);
    let peer = Arc::new(Peer(Mutex::new(PeerState {
        instance: instance.map(str::to_owned),
        ready,
        timeout_ms: 300_000,
        journal: Some(rig.root.path().join("state.sqlite")),
        stop_ms: Some(0),
        ..Default::default()
    })));
    rig.remotes.insert("0".into(), peer.clone());
    rig.submit(submission);
    (rig, peer)
}

include!("pool_placement_lease_tests/preparation_and_renewal.rs");
include!("pool_placement_lease_tests/fenced_successor.rs");
include!("pool_placement_lease_tests/settlement.rs");
include!("pool_placement_lease_tests/legacy_and_failure.rs");
include!("pool_placement_lease_tests/restart.rs");
