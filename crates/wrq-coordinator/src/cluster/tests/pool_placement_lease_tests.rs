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

#[test]
fn placement_cold_preparation_does_not_spend_the_execution_lease() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().cold = true;
    crate::pool_service::refresh(&mut rig.coordinator, &rig.remotes, &mut rig.tasks).unwrap();
    rig.settle(0);
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 0).unwrap();
    assert!(rig.job("job").placement_lease.is_none());
    // The prepare call is observed after a healthy image pull and create lasting 70 seconds.
    rig.settle(70_000);
    for now in [70_000, 70_100] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    assert!(peer
        .calls
        .iter()
        .any(|call| call.verb == "runner-placement-prepare"));
    assert!(!peer.calls.iter().any(|call| call.verb == "runner-start"));
    let launch = peer
        .calls
        .iter()
        .find(|call| call.verb == "runner-placement-launch")
        .unwrap();
    assert_eq!(
        launch.placement_grant.as_ref().unwrap().deadline_ms,
        130_000
    );
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
}

#[test]
fn placement_dispatch_requires_settlement_even_on_a_lease_ready_runner() {
    for (instance, ready) in [
        (Some("runner"), true),
        (Some("runner"), false),
        (None, false),
    ] {
        let (mut rig, peer) = lease_rig(instance, ready, container("job"));
        peer.0.lock().unwrap().old = true;
        rig.step(0);
        peer.0.lock().unwrap().silent = true;
        rig.step(150_000);
        assert_eq!(rig.job("job").phase, Phase::Running);
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

#[test]
fn placement_dispatch_requires_the_prepare_and_launch_capability() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().missing_handoff = true;
    rig.step(0);
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
    assert!(peer.calls.iter().all(|call| call.verb != PLACEMENT_PREPARE));
}

#[test]
fn placement_with_declared_outputs_uses_legacy_start() {
    for copied_at in [70_000, 600_000] {
        let mut submission = container("job");
        submission.job_file.push_str("\noutputs=['state']\n");
        let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
        rig.step(0);
        peer.0.lock().unwrap().ended = true;
        rig.step(copied_at);
        assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

#[test]
fn renews_a_placement_lease_every_fifteen_seconds() {
    let (mut rig, peer) = rig(Some("runner"), true);
    for now in [0, 14_999, 15_000, 29_999, 30_000] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    let grants: Vec<_> = peer
        .calls
        .iter()
        .filter_map(|call| {
            call.placement_grant
                .as_ref()
                .map(|grant| (call.verb.as_str(), grant.deadline_ms))
        })
        .collect();
    assert_eq!(
        grants,
        [
            (PLACEMENT_LAUNCH, 60_000),
            (PLACEMENT_RENEW, 75_000),
            (PLACEMENT_RENEW, 90_000)
        ]
    );
}

#[test]
fn renewal_cannot_extend_past_timeout_even_if_runner_still_reports_running() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    for now in [0, 15_000, 30_000, 45_000, 60_000, 75_000, 82_000, 100_000] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    let deadlines: Vec<_> = peer
        .calls
        .iter()
        .filter(|call| call.verb == PLACEMENT_RENEW)
        .map(|call| call.placement_grant.as_ref().unwrap().deadline_ms)
        .collect();
    assert_eq!(deadlines, [75_000, 90_000, 105_000, 112_000]);
    assert_eq!(rig.job("job").phase, Phase::Running);
}

#[test]
fn healthy_placement_settles_timeout_after_stop_and_log_capture() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    for now in [0, 15_000, 30_000, 45_000, 60_000, 75_000, 82_000] {
        rig.step(now);
    }
    {
        let mut state = peer.0.lock().unwrap();
        state.ended = true;
        state.timed_out_at = Some(122_000);
        state.stop_ms = Some(92_000);
        state.cleanup_pending = true;
    }
    // No partition: 82 s timeout, 10 s stop and 30 s log capture. The last
    // execution deadline is 112 s, so an execution report cannot settle this.
    assert_eq!(peer.0.lock().unwrap().deadline, Some(112_000));
    rig.step(122_000);
    assert_eq!(rig.job("job").phase, Phase::Running, "cleanup is pending");
    peer.0.lock().unwrap().cleanup_pending = false;
    rig.step(123_000);
    assert_eq!(rig.job("job").phase, Phase::Ended);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Timeout));
    assert_eq!(rig.job("job").ended_ms, Some(122_000));
}

#[test]
fn freeze_ready_placement_thaws_past_its_wall_clock_timeout() {
    let mut submission = container("job");
    submission.job_file.push_str("\nfreeze=true\n");
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    rig.step(0);
    peer.0.lock().unwrap().frozen = true;
    rig.step(30_000);
    assert!(rig.job("job").attempt.as_ref().unwrap().frozen);
    peer.0.lock().unwrap().frozen = false;
    rig.step(95_000);
    assert!(!rig.job("job").attempt.as_ref().unwrap().frozen);
    assert_eq!(rig.job("job").phase, Phase::Running);
    peer.0.lock().unwrap().ended = true;
    rig.step(100_000);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
    assert!(peer.calls.iter().any(|call| call.verb == "runner-unfreeze"));
    assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
}

#[test]
fn take_back_releases_a_load_freeze_only_on_owning_runner_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    let id = wrq_core::JobId::new("job");
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .freeze_by_load(&id, 90.0, Some("runner".into()), 1);
    peer.0.lock().unwrap().silent = true;
    rig.step(150_000);
    assert!(rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    {
        let mut peer = peer.0.lock().unwrap();
        peer.silent = false;
        peer.ended = true;
        peer.instance = Some("replacement".into());
    }
    rig.step(150_001);
    assert!(rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    peer.0.lock().unwrap().instance = Some("runner".into());
    rig.step(150_002);
    assert!(!rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|call| call.placement_cleanup.is_some()));
}

struct InventoryOnly;
impl RunnerClient for InventoryOnly {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        assert!(matches!(
            request.verb.as_str(),
            "runner-info" | "runner-retain"
        ));
        Ok(RunnerReply {
            host: Some("1".into()),
            instance: Some("upgraded".into()),
            placement_lease: true,
            placement_settlement: true,
            placement_prepare_launch: true,
            placement_successors: true,
            ..Default::default()
        })
    }
}

#[test]
fn opted_in_fenced_loss_requeues_with_a_new_attempt_identity() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    rig.step(0);
    let before = rig.job("job").attempt_id();
    let old_report = peer
        .call(&RunnerRequest::new("runner-poll", &before))
        .unwrap();
    peer.0.lock().unwrap().silent = true;
    rig.step(149_999);
    assert_eq!(rig.job("job").phase, Phase::Running);
    rig.step(150_000);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    assert_ne!(rig.job("job").attempt_id(), before);
    let successor = rig.job("job").attempt_id();
    rig.step(150_001);
    assert_eq!(rig.job("job").attempt_id(), successor);
    restart(&mut rig, 150_002);
    assert_eq!(rig.job("job").attempt_id(), successor);
    assert!(rig.pool().has_retired_placement("0"));

    // This runner can fence initial attempts, but predates successor support.
    {
        let mut state = peer.0.lock().unwrap();
        state.silent = false;
        state.ended = true;
        state.missing_successors = true;
    }
    rig.step(150_003);
    assert!(!rig.pool().has_retired_placement("0"));
    assert!(rig.pool().hosts["0"].available);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    let waiting = rig.coordinator.client_waiting(150_003);
    let reason = "waiting for a runner that supports fenced successors";
    assert_eq!(waiting["job"][0].full, reason);
    assert_eq!(waiting["job"][0].short, reason);
    assert!(waiting["job"][0].numbers.is_none());
    assert_eq!(
        rig.coordinator
            .state
            .queued_reason(rig.job("job"))
            .as_deref(),
        Some(reason)
    );
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .all(|call| call.id != successor));

    // A second runner advertises successor support but its host refuses this job.
    let mut host = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"])
        .hosts
        .remove("1")
        .unwrap();
    host.accept = Some(wrq_core::PoolAccept {
        jobs: Some(vec!["other-job".into()]),
        ..Default::default()
    });
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .insert("1".into(), host);
    rig.remotes.insert("1".into(), Arc::new(InventoryOnly));
    rig.step(150_004);
    assert!(rig.pool().hosts["1"].available);
    assert!(rig.coordinator.lease_runners["1"].1);
    let id = wrq_core::JobId::new("job");
    assert_eq!(
        rig.pool().waiting_reason("1", &id).as_deref(),
        Some("not accepted by accept.jobs")
    );
    assert_eq!(
        rig.coordinator.client_waiting(150_004)["job"][0].full,
        reason
    );

    peer.0.lock().unwrap().missing_successors = false;
    rig.step(150_005);
    assert_eq!(rig.job("job").phase, Phase::Running);
    assert!(!rig.coordinator.client_waiting(150_005).contains_key("job"));
    assert!(rig.job("job").attempt.is_some());
    crate::pool_service::settle_task(&mut rig.coordinator, "job", Ok(old_report), 150_006).unwrap();
    assert_eq!(rig.job("job").attempt_id(), successor);
    assert!(rig.job("job").fault.is_none());
    assert!(rig.job("job").outcome.is_none());
}

#[test]
fn opted_in_fenced_placement_stops_on_its_third_loss() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    rig.step(0);
    for (number, expires) in [(0, 150_000), (1, 300_001), (2, 450_002)] {
        assert_eq!(rig.job("job").attempt_number, number);
        let attempt = rig.job("job").attempt_id();
        // Seal a settlement but lose contact before the cleaned report reaches the coordinator.
        {
            let mut state = peer.0.lock().unwrap();
            state.ended = true;
            state.stop_ms = Some(expires - 91_000);
        }
        let old_report = peer
            .call(&RunnerRequest::new("runner-poll", &attempt))
            .unwrap();
        assert!(old_report.placement_stop_ms.is_some());
        peer.0.lock().unwrap().silent = true;
        rig.step(expires);
        if number == 2 {
            assert_eq!(rig.job("job").phase, Phase::Ended);
            assert!(
                matches!(&rig.job("job").outcome, Some(Outcome::Error(reason)) if reason.contains("lost 3 times"))
            );
        } else {
            assert_eq!(rig.job("job").phase, Phase::Queued);
            let mut state = peer.0.lock().unwrap();
            state.silent = false;
            state.ended = true;
            drop(state);
            rig.step(expires + 1);
        }
        crate::pool_service::settle_task(&mut rig.coordinator, "job", Ok(old_report), expires + 1)
            .unwrap();
        assert_eq!(rig.job("job").attempt_number, (number + 1).min(2));
    }
}

#[test]
fn opted_in_abandoned_preparation_requeues_without_authorizing_the_old_attempt() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    peer.0.lock().unwrap().drop_prepare_reply = true;
    rig.step(0);
    peer.0.lock().unwrap().silent = true;
    rig.step(1_205_000);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    peer.0.lock().unwrap().silent = false;
    rig.step(1_205_001);
    let calls = &peer.0.lock().unwrap().calls;
    assert!(calls
        .iter()
        .any(|call| call.id == "job-1" && call.verb == PLACEMENT_PREPARE));
    assert!(calls
        .iter()
        .all(|call| call.id != "job" || call.verb != PLACEMENT_LAUNCH));
}

#[test]
fn expired_placement_uses_last_issued_grant_and_holds_cpus_until_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    peer.0.lock().unwrap().drop_renewal = true;
    rig.step(15_000);
    peer.0.lock().unwrap().silent = true;
    for now in [150_000, 164_999] {
        rig.step(now);
        assert_eq!(rig.job("job").phase, Phase::Running);
    }
    rig.step(165_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().silent = false;
    rig.step(165_001);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().ended = true;
    rig.step(165_002);
    assert!(!rig.job("job").host_lost_cpu_hold);
    assert!(
        matches!(&rig.job("job").outcome, Some(Outcome::Error(reason)) if reason.starts_with("host lost"))
    );
}

#[test]
fn sealed_pool_attempt_reports_cleanup_without_settling() {
    use crate::runner_service_tests::placement_wire_call;

    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    let runner = wrq_runner::Runner::open(
        rig.root.path().join("attempts"),
        wrq_runner::RunnerConfig {
            host: "0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let now = crate::service::now();
    let peer = Arc::new(Peer(Mutex::new(PeerState {
        instance: Some(runner.instance().into()),
        ready: true,
        timeout_ms: 300_000,
        journal: Some(rig.root.path().join("state.sqlite")),
        stop_ms: Some(now),
        ..Default::default()
    })));
    rig.remotes.insert("0".into(), peer);
    rig.submit(container("job"));
    rig.step(now);
    let grant = rig
        .job("job")
        .placement_lease
        .as_ref()
        .unwrap()
        .grant
        .clone();
    // Pretend the execution acknowledgement was lost: the display must not recreate it.
    rig.coordinator
        .state
        .jobs
        .get_mut("job")
        .unwrap()
        .placement_lease
        .as_mut()
        .unwrap()
        .acknowledged = 0;
    let expiry = rig.root.path().join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    std::fs::write(
        expiry.join("job.json"),
        serde_json::json!({
            "host": "0", "instance": runner.instance(), "deadline_ms": grant.deadline_ms,
            "sealed": true, "settlement_stop_ms": now
        })
        .to_string(),
    )
    .unwrap();
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.id = "job".into();
    ended.host = "0".into();
    ended.cleaned = false;
    crate::pool_service::cache(rig.root.path(), &ended, false).unwrap();
    let wire = |verb| {
        placement_wire_call(
            rig.root.path(),
            &runner,
            verb,
            serde_json::json!({"id":"job"}),
        )
    };
    let reply = wire("runner-poll");
    assert!(reply["error"].is_null(), "{reply}");
    assert!(reply["attempt"].is_null(), "{reply}");
    assert_eq!(reply["safe_to_release"], false);
    for (field, value) in [
        ("instance", "other".into()),
        ("placement_cleaning_up", "other-attempt".into()),
        ("placement_stop_ms", grant.deadline_ms.into()),
    ] {
        let mut wrong = reply.clone();
        wrong[field] = value;
        crate::pool_service::settle_task(
            &mut rig.coordinator,
            "job",
            Ok(serde_json::from_value(wrong).unwrap()),
            now + 1,
        )
        .unwrap();
        assert!(!rig.job("job").cleaning_up, "accepted wrong {field}");
    }
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "job",
        Ok(serde_json::from_value(reply).unwrap()),
        now + 1,
    )
    .unwrap();
    let job = rig.job("job");
    assert_eq!(job.reported_phase(), Phase::Stopping);
    assert!(job.cleaning_up);
    assert!(job.outcome.is_none());
    assert_eq!(job.placement_lease.as_ref().unwrap().acknowledged, 0);
    assert_eq!(rig.pool().hosts["0"].ledger.running().len(), 1);
    ended.cleaned = true;
    crate::pool_service::cache(rig.root.path(), &ended, false).unwrap();
    let reply = placement_wire_call(
        rig.root.path(),
        &runner,
        "runner-poll",
        serde_json::json!({"id":"job"}),
    );
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "job",
        Ok(serde_json::from_value(reply).unwrap()),
        now + 2,
    )
    .unwrap();
    assert_eq!(rig.job("job").phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn expired_or_mismatched_placement_reports_do_not_settle() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.instance = Some("other".into());
        peer.ended = true;
    }
    let wrong = peer.call(&RunnerRequest::new("runner-poll", "job"));
    crate::pool_service::settle_task(&mut rig.coordinator, "job", wrong, 1).unwrap();
    assert_eq!(rig.job("job").phase, Phase::Running);
    {
        let mut state = peer.0.lock().unwrap();
        state.instance = Some("runner".into());
        state.deadline = Some(60_001);
    }
    rig.step(2);
    assert_eq!(rig.job("job").phase, Phase::Running);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.deadline = Some(60_000);
        peer.stop_ms = None;
    }
    rig.step(3);
    assert_eq!(rig.job("job").phase, Phase::Running, "no verified stop");
    peer.0.lock().unwrap().stop_ms = Some(60_000);
    rig.step(60_000);
    assert_eq!(
        rig.job("job").phase,
        Phase::Running,
        "stop not proven before expiry"
    );
    peer.0.lock().unwrap().stop_ms = Some(1_000);
    rig.step(71_000);
    assert_eq!(
        rig.job("job").phase,
        Phase::Running,
        "settlement report outside skew fence"
    );
    rig.step(76_001);
    assert_eq!(rig.job("job").phase, Phase::Running, "settlement expired");
    peer.0.lock().unwrap().ended = false;
    rig.step(150_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(
        !rig.pool().hosts["0"].available,
        "shared capacity still held"
    );
}

#[test]
fn settled_placement_relays_logs_and_refreshes_retention_after_grant_expiry() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    peer.0.lock().unwrap().ended = true;
    rig.step(1);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    peer.logs_checked(rig.job("job"), 0).unwrap();
    peer.0.lock().unwrap().history_expired = true;
    rig.step(60_001);
    assert!(rig.root.path().join("attempts/expired/job").is_file());
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    for verb in ["runner-logs", "runner-recover"] {
        assert!(peer
            .calls
            .iter()
            .any(|request| request.verb == verb && request.settled_history));
    }
}

#[test]
fn old_and_enforcer_unready_runners_keep_legacy_lost_grace() {
    for instance in [None, Some("runner")] {
        let mut submission = container("job");
        submission.rerun_on_loss = true;
        let (mut rig, peer) = lease_rig(instance, false, submission);
        rig.step(0);
        peer.0.lock().unwrap().silent = true;
        rig.step(150_000);
        assert_eq!(rig.job("job").phase, Phase::Running);
        rig.step(630_000);
        assert_eq!(rig.job("job").contact, JobContact::HostLost);
        assert!(rig.job("job").host_lost_cpu_hold);
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

#[test]
fn downgrade_between_discovery_and_start_never_falls_back_to_legacy_start() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().refuses_start = true;
    rig.step(0);
    assert!(rig.job("job").attempt.is_none());
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == PLACEMENT_LAUNCH));
    assert!(peer.calls.iter().all(|call| call.verb != "runner-start"));
}

#[test]
fn placement_preparation_failure_settles_without_an_execution_grant() {
    use std::io::Write as _;
    struct Local {
        root: std::path::PathBuf,
        runner: wrq_runner::Runner,
    }
    impl RunnerClient for Local {
        fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
            let reply = crate::runner_service_tests::placement_wire_call(
                &self.root,
                &self.runner,
                &request.verb,
                serde_json::to_value(request)?,
            );
            crate::runner_transport::runner_result(&request.verb, serde_json::from_value(reply)?)
        }
    }
    let fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    let root = rig.root.path().canonicalize().unwrap().join("runner");
    let config = wrq_runner::RunnerConfig {
        host: "0".into(),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let ready = std::fs::File::create(expiry.join("settlement-ready")).unwrap();
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    (&ready).write_all(engine.text().trim().as_bytes()).unwrap();
    ready.try_lock().unwrap();
    let local = Arc::new(Local { root, runner });
    rig.remotes.insert("0".into(), local.clone());
    for (id, policy, expected) in [
        ("job", "", "docker compose pull failed"),
        (
            "no-pull",
            "    pull_policy: never\n",
            "pull_policy is never",
        ),
        (
            "refresh",
            "    pull_policy: always\n",
            "docker compose create failed",
        ),
        ("image-mount", "", "docker compose create failed"),
        ("external-volume", "", "docker compose create failed"),
        ("external-network", "", "docker compose create failed"),
    ] {
        if id == "refresh" {
            // Keep a local copy even though the service's registry has become unavailable.
            fake.image("missing.invalid/unavailable:1", rig.root.path());
        }
        let mut submission = container(id);
        let compose = if id == "image-mount" {
            fake.image("alpine:3.20", rig.root.path());
            "services:\n  job:\n    image: alpine:3.20\n    volumes: [{type: image, source: missing.invalid/mount:1, target: /mount}]\n".into()
        } else if id == "external-volume" {
            fake.image("busybox:1.37", rig.root.path());
            "services:\n  job:\n    image: busybox:1.37\n    volumes: [shared:/data]\nvolumes:\n  shared: {external: true}\n".into()
        } else if id == "external-network" {
            "services:\n  job:\n    image: alpine:3.20\n    networks: [shared]\nnetworks:\n  shared: {external: true}\n".into()
        } else {
            format!("services:\n  job:\n    image: missing.invalid/unavailable:1\n{policy}    volumes: [data:/data]\nvolumes:\n  data: {{}}\n")
        };
        submission.archive = crate::archive_tests::archive_files(&[("compose.yml", &compose)]);
        rig.submit(submission);
        rig.step(crate::service::now());
        let attempt = local.runner.attempt(id).unwrap();
        assert!(
            matches!(attempt.outcome, Some(Outcome::Error(ref error)) if error.contains(expected)),
            "{attempt:?}"
        );
        assert!(
            attempt.cleaned,
            "{id}: a definite pre-container failure must clean up on the same boot"
        );
        assert!(local.runner.resources(id).unwrap().is_empty());
        assert_eq!(rig.job(id).outcome, attempt.outcome);
        assert!(rig.job(id).placement_lease.is_none());
        assert_eq!(
            rig.job(id).placement_preparation.is_none(),
            matches!(
                id,
                "refresh" | "image-mount" | "external-volume" | "external-network"
            )
        );
        assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    }
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build")));
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --build job")));
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains(" pull job"))
            .count(),
        1
    );
}

#[test]
fn placement_cancel_after_undelivered_launch_keeps_cancellation() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_launch_request = true;
    rig.step(1);
    assert!(rig.job("job").placement_lease.is_some());
    assert!(peer.0.lock().unwrap().deadline.is_none());
    assert!(rig.coordinator.cancel("job", 2).unwrap());
    peer.0.lock().unwrap().instance = Some("replacement".into());
    rig.step(2);
    assert_eq!(
        rig.job("job").phase,
        Phase::Stopping,
        "wrong runner cannot settle"
    );
    peer.0.lock().unwrap().instance = Some("runner".into());
    rig.step(3);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Cancelled));
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .all(|call| call.verb != PLACEMENT_LAUNCH));
}

#[test]
fn placement_restart_recovers_the_issued_but_undelivered_grant() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_launch_request = true;
    rig.step(1);
    let deadline = rig
        .job("job")
        .placement_lease
        .as_ref()
        .unwrap()
        .grant
        .deadline_ms;
    assert_eq!(deadline, 60_001);
    assert!(peer.0.lock().unwrap().deadline.is_none());
    restart(&mut rig, 35_000);
    assert_eq!(
        rig.job("job")
            .placement_lease
            .as_ref()
            .unwrap()
            .grant
            .deadline_ms,
        deadline
    );
    rig.step(35_000);
    let peer = peer.0.lock().unwrap();
    assert_eq!(peer.deadline, Some(deadline));
    assert_eq!(
        peer.calls
            .iter()
            .filter(|call| call.verb == PLACEMENT_PREPARE)
            .count(),
        1
    );
}

#[test]
fn placement_abandoned_prepare_keeps_its_hold_until_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_prepare_reply = true;
    rig.step(0);
    peer.0.lock().unwrap().silent = true;
    rig.step(1_205_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().silent = false;
    rig.step(1_205_001);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(!rig.job("job").host_lost_cpu_hold);
    let peer = peer.0.lock().unwrap();
    assert!(!peer.prepared);
    assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
}

fn restart(rig: &mut Rig, now: u64) {
    rig.coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&rig.root.path().join("state.sqlite")).unwrap(),
        rig.root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(now);
    rig.tasks = crate::pool_service::recover_admissions(&rig.coordinator, &rig.remotes).unwrap();
    rig.settle(now);
}

#[test]
fn placement_recovers_a_lost_prepare_reply_and_a_lost_launch_reply() {
    let (mut rig, peer) = rig(Some("runner"), true);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.drop_prepare_reply = true;
        peer.drop_launch_reply = true;
    }
    rig.step(0);
    assert!(rig.job("job").placement_lease.is_none());
    restart(&mut rig, 35_000);
    rig.step(35_000);
    assert!(rig.job("job").attempt.is_none(), "launch reply was lost");
    {
        let mut peer = peer.0.lock().unwrap();
        assert_eq!(peer.deadline, Some(95_000));
        peer.ended = true;
        peer.stop_ms = Some(36_000);
    }
    rig.step(36_000);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    assert_eq!(
        peer.calls
            .iter()
            .filter(|call| call.verb == PLACEMENT_PREPARE)
            .count(),
        1
    );
    assert!(!peer.calls.iter().any(|call| call.verb == "runner-start"));
}
