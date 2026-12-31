//! Simulated GCE spot preemption tests verifying fenced host-loss handling (`rerun_on_loss = true`
//! with placement lease creates a fenced successor; unleased or non-opted-in jobs end `error: host
//! lost`) integrated with `ElasticReconciler` and `CloudProvider`.

use super::{container, Rig, RunnerClient, RunnerReply, RunnerRequest};
use crate::{
    cloud_provider::{CloudInstance, CloudInstanceStatus, CloudProvider},
    elastic_reconciler::{ElasticReconcileEvent, ElasticReconciler},
    enrollment::{ElasticHostPhase, VerifiedInstance},
    pool_config::ElasticGroupConfig,
    runner_transport::{PLACEMENT_LAUNCH, PLACEMENT_PREPARE, PLACEMENT_RENEW},
    Request,
};
use anyhow::{bail, Result};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use wrq_core::{HostConfig, JobKind};
use wrq_runner::{Outcome, Phase};

#[derive(Default)]
struct SpotCloudState {
    instances: BTreeMap<String, CloudInstanceStatus>,
    deleted: Vec<Vec<String>>,
}

#[derive(Clone, Default)]
struct SpotFakeCloud {
    state: Arc<Mutex<SpotCloudState>>,
}

impl SpotFakeCloud {
    fn set(&self, name: &str, status: CloudInstanceStatus) {
        self.state
            .lock()
            .unwrap()
            .instances
            .insert(name.to_owned(), status);
    }

    fn deleted(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap().deleted.clone()
    }
}

impl CloudProvider for SpotFakeCloud {
    fn list(&self, _group: &ElasticGroupConfig) -> Result<Vec<CloudInstance>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .instances
            .iter()
            .map(|(name, &status)| CloudInstance {
                name: name.clone(),
                status,
            })
            .collect())
    }

    fn create(&self, _group: &ElasticGroupConfig, _desired_size: u32) -> Result<()> {
        Ok(())
    }

    fn delete(&self, _group: &ElasticGroupConfig, instances: &[String]) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        st.deleted.push(instances.to_vec());
        for name in instances {
            st.instances.remove(name);
        }
        Ok(())
    }
}

struct SpotRunnerState {
    host: String,
    instance: String,
    lease_ready: bool,
    silent: bool,
    ended: bool,
    prepared: bool,
    deadline_ms: Option<u64>,
    stop_ms: Option<u64>,
}

struct SpotRunner(Mutex<SpotRunnerState>);

impl SpotRunner {
    fn new(host: &str, instance: &str, lease_ready: bool) -> Arc<Self> {
        Arc::new(Self(Mutex::new(SpotRunnerState {
            host: host.to_owned(),
            instance: instance.to_owned(),
            lease_ready,
            silent: false,
            ended: false,
            prepared: false,
            deadline_ms: None,
            stop_ms: None,
        })))
    }
}

impl RunnerClient for SpotRunner {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let mut state = self.0.lock().unwrap();
        if state.silent {
            bail!("spot VM preempted: runner transport unreachable");
        }
        let mut reply = RunnerReply {
            host: Some(state.host.clone()),
            instance: Some(state.instance.clone()),
            placement_lease: request.verb == "runner-info" && state.lease_ready,
            placement_settlement: request.verb == "runner-info" && state.lease_ready,
            placement_prepare_launch: request.verb == "runner-info" && state.lease_ready,
            placement_successors: request.verb == "runner-info" && state.lease_ready,
            ..RunnerReply::default()
        };
        match request.verb.as_str() {
            PLACEMENT_PREPARE => {
                state.prepared = true;
                state.deadline_ms = None;
                reply.placement_prepared = true;
            }
            PLACEMENT_LAUNCH | PLACEMENT_RENEW => {
                if request.verb == PLACEMENT_LAUNCH && !state.prepared {
                    bail!("launch before prepare");
                }
                let grant = request.placement_grant.as_ref().unwrap();
                state.deadline_ms = Some(grant.deadline_ms);
            }
            _ => {}
        }
        if matches!(
            request.verb.as_str(),
            PLACEMENT_PREPARE | PLACEMENT_LAUNCH | PLACEMENT_RENEW | "runner-start" | "runner-poll"
        ) {
            let mut attempt = crate::pool_service_tests::ended_attempt();
            attempt.id.clone_from(&request.id);
            attempt.host.clone_from(&state.host);
            attempt.started_ms = 0;
            if request.verb == PLACEMENT_PREPARE {
                attempt.phase = Phase::Queued;
                attempt.outcome = None;
                attempt.ended_ms = None;
                attempt.cleaned = false;
            } else if state.ended {
                attempt.phase = Phase::Ended;
                attempt.outcome = Some(Outcome::Passed);
                attempt.cleaned = true;
            } else {
                attempt.phase = Phase::Running;
                attempt.outcome = None;
                attempt.ended_ms = None;
                attempt.cleaned = false;
            }
            reply.attempt = Some(attempt);
            reply.placement_deadline_ms = state.deadline_ms;
            reply.placement_stop_ms = state.stop_ms.filter(|_| state.ended);
        }
        Ok(reply)
    }
}

fn spot_group() -> ElasticGroupConfig {
    let host_template = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    ElasticGroupConfig {
        name: "gcp-spot".into(),
        provider: "fake".into(),
        project: "proj".into(),
        zone: "europe-west4-a".into(),
        zones: vec!["europe-west4-a".into()],
        instance_group: "wrq-spot-mig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template,
        kinds: vec![JobKind::Container],
        min_hosts: 0,
        max_hosts: 2,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: None,
    }
}

fn setup_spot_rig(
    lease_ready: bool,
    rerun_on_loss: bool,
) -> (Rig, Arc<SpotRunner>, SpotFakeCloud, ElasticReconciler) {
    let mut rig = Rig::new(&["linux/amd64"]);
    let group = spot_group();
    rig.coordinator.set_elastic_groups(vec![group.clone()]);
    rig.coordinator
        .set_live_elastic_groups(BTreeSet::from([group.name.clone()]));

    let key = SecretKey::from_bytes(&[7u8; 32]);
    let verified = VerifiedInstance {
        provider: group.provider.clone(),
        project_id: group.project.clone(),
        zone: group.zone.clone(),
        instance_name: "0".into(),
    };
    rig.coordinator
        .state
        .enrolled_hosts
        .enroll(&[group], &verified, key.public(), 0)
        .unwrap();

    let runner = SpotRunner::new("0", "spot-vm-0", lease_ready);
    rig.remotes
        .insert("0".into(), Arc::clone(&runner) as Arc<dyn RunnerClient>);
    let cloud = SpotFakeCloud::default();
    cloud.set("0", CloudInstanceStatus::Running);
    let mut reconciler = ElasticReconciler::new();
    reconciler.register_provider("fake", Arc::new(cloud.clone()));

    let mut submission = container("spot-job");
    submission.rerun_on_loss = rerun_on_loss;
    let mut req = Request::new("submit");
    req.submission = Some(submission);
    rig.coordinator.handle(&req, 0).unwrap();
    rig.step(0);
    assert_eq!(rig.job("spot-job").phase, Phase::Running);
    assert_eq!(
        rig.job("spot-job").placement_lease.is_some(),
        lease_ready,
        "placement lease presence must match watchdog readiness"
    );
    (rig, runner, cloud, reconciler)
}

// r[verify cluster.placement-lease]
#[test]
fn spot_preemption_fenced_opted_in_creates_successor_and_runs_on_replacement_host() {
    let (mut rig, runner, cloud, mut reconciler) = setup_spot_rig(true, true);
    let original_attempt = rig.job("spot-job").attempt_id();

    // GCE spot preemption: VM becomes Terminated in cloud and runner goes silent.
    cloud.set("0", CloudInstanceStatus::Terminated);
    runner.0.lock().unwrap().silent = true;

    // Reconciler marks VM Lost and deletes it in cloud, but does NOT depart it while job is live.
    let ev = reconciler.reconcile_now(&mut rig.coordinator, None, 10_000);
    assert!(ev.contains(&ElasticReconcileEvent::MarkedLost {
        group: "gcp-spot".into(),
        host: "0".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DeletedInstances {
        group: "gcp-spot".into(),
        instances: vec!["0".into()],
    }));
    assert!(!ev
        .iter()
        .any(|e| matches!(e, ElasticReconcileEvent::DepartedHost { .. })));
    assert_eq!(cloud.deleted(), vec![vec!["0".to_owned()]]);
    // Direct premature departure of Lost host with live job is refused so contact_tick can fence.
    assert!(rig.coordinator.depart_enrolled_host(None, "0").is_err());

    // Advance past lease + grace (take_back_at = 150_000 ms): job requeues as a fenced successor.
    rig.step(149_999);
    assert_eq!(rig.job("spot-job").phase, Phase::Running);
    rig.step(150_000);
    assert_eq!(rig.job("spot-job").phase, Phase::Queued);
    assert!(rig.job("spot-job").placement_successor);
    assert_ne!(rig.job("spot-job").attempt_id(), original_attempt);
    assert!(rig.pool().has_retired_placement("0"));

    // Now that all live jobs on VM "0" are fenced/settled, reconciler cleanly departs VM "0"
    // and prunes its retired placements from the pool.
    let ev = reconciler.reconcile_now(&mut rig.coordinator, None, 160_000);
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-spot".into(),
        host: "0".into(),
    }));
    assert_eq!(
        rig.coordinator.state.enrolled_hosts.hosts["0"].effective_phase(),
        ElasticHostPhase::Departed
    );
    assert!(!rig.pool().hosts.contains_key("0"));
    assert!(!rig.pool().has_retired_placement("0"));

    // Settling a late retired-placement cleanup reply after departure must not panic.
    crate::pool_service::settle_retired_placement(
        &mut rig.coordinator,
        &original_attempt,
        Ok(RunnerReply::default()),
        160_000,
    )
    .unwrap();

    // Late %load: and @ inventory replies for the departed VM return Ok without repopulating
    // runner capability caches, while genuinely unknown hosts still error.
    let late_reply = || RunnerReply {
        host: Some("0".into()),
        instance: Some("spot-vm-0".into()),
        placement_settlement: true,
        placement_prepare_launch: true,
        placement_successors: true,
        ..RunnerReply::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, "%load:0", Ok(late_reply()), 160_000)
        .unwrap();
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(late_reply()), 160_000)
        .unwrap();
    assert!(!rig.coordinator.lease_runners.contains_key("0"));
    assert!(crate::pool_service::settle_task(
        &mut rig.coordinator,
        "%load:nonexistent",
        Ok(late_reply()),
        160_000,
    )
    .is_err());
    assert!(crate::pool_service::settle_task(
        &mut rig.coordinator,
        "@nonexistent",
        Ok(late_reply()),
        160_000,
    )
    .is_err());

    // Replacement elastic host "1" enrolls with watchdog/successor support and completes the job.
    let host1 = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"])
        .hosts
        .remove("1")
        .unwrap();
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .insert("1".into(), host1);
    let runner1 = SpotRunner::new("1", "spot-vm-1", true);
    rig.remotes
        .insert("1".into(), Arc::clone(&runner1) as Arc<dyn RunnerClient>);
    rig.step(160_001);
    assert_eq!(rig.job("spot-job").phase, Phase::Running);
    assert_eq!(rig.job("spot-job").host.as_deref(), Some("1"));

    {
        let mut st = runner1.0.lock().unwrap();
        st.ended = true;
        st.stop_ms = Some(161_500);
    }
    rig.step(162_000);
    assert_eq!(rig.job("spot-job").phase, Phase::Ended);
    assert_eq!(rig.job("spot-job").outcome, Some(Outcome::Passed));
}

// r[verify cluster.placement-lease]
#[test]
fn spot_preemption_leased_non_opted_in_ends_host_lost_and_departs() {
    let (mut rig, runner, cloud, mut reconciler) = setup_spot_rig(true, false);

    cloud.set("0", CloudInstanceStatus::Terminated);
    runner.0.lock().unwrap().silent = true;
    let _ = reconciler.reconcile_now(&mut rig.coordinator, None, 10_000);

    // After lease + grace expires, non-opted-in job ends `error: host lost` (not requeued).
    rig.step(150_000);
    assert_eq!(rig.job("spot-job").phase, Phase::Ended);
    assert!(
        matches!(&rig.job("spot-job").outcome, Some(Outcome::Error(msg)) if msg.starts_with("host lost")),
        "expected host lost error, got {:?}",
        rig.job("spot-job").outcome
    );

    let ev = reconciler.reconcile_now(&mut rig.coordinator, None, 160_000);
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-spot".into(),
        host: "0".into(),
    }));
    assert!(!rig.job("spot-job").host_lost_cpu_hold);
    assert!(rig.job("spot-job").fault.is_none());
    // Subsequent tick must succeed without failing on the departed host's cleared CPU hold.
    rig.step(160_001);
}

// r[verify cluster.host-contact]
#[test]
fn spot_preemption_unleased_ends_host_lost_regardless_of_rerun_on_loss() {
    for rerun_on_loss in [true, false] {
        let (mut rig, runner, cloud, mut reconciler) = setup_spot_rig(false, rerun_on_loss);

        cloud.set("0", CloudInstanceStatus::Terminated);
        runner.0.lock().unwrap().silent = true;
        let _ = reconciler.reconcile_now(&mut rig.coordinator, None, 10_000);

        // Advance past contact down + lost_grace (default 15s + 600s = 615s).
        rig.step(16_000);
        rig.step(700_000);
        assert_eq!(
            rig.job("spot-job").phase,
            Phase::Ended,
            "unleased job (rerun_on_loss={rerun_on_loss}) must end host lost, not requeue"
        );
        assert!(
            matches!(&rig.job("spot-job").outcome, Some(Outcome::Error(msg)) if msg.starts_with("host lost")),
            "expected host lost error, got {:?}",
            rig.job("spot-job").outcome
        );

        let ev = reconciler.reconcile_now(&mut rig.coordinator, None, 710_000);
        assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
            group: "gcp-spot".into(),
            host: "0".into(),
        }));
        rig.step(710_001);
    }
}
