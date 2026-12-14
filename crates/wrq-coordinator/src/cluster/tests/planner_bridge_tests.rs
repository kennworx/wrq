use crate::model::{Job, Source, State};
use crate::planner_bridge::{ordered_waiting_ids, plan_state};
use std::collections::{BTreeMap, BTreeSet};
use wrq_core::{
    HostConfig, JobId, JobKind, JobRequest, Ledger, OwnerPolicy, PlacementPolicy,
    PlacementStrategy, PlacementTarget, PlanAction, Pool, PoolHost, PoolJob,
};
use wrq_runner::Phase;

fn host_config_with_placement() -> HostConfig {
    HostConfig::parse(
        "freeze_on_overload = true\n\
         [cpus]\n\
         tla = [4, 5, 6, 7]\n\
         general = [0, 1, 2, 3]\n\
         [memory]\n\
         total = '32GiB'\n\
         reserve = '2GiB'\n\
         [overload_freeze]\n\
         freeze_percent = 120\n\
         unfreeze_percent = 90\n\
         [placement]\n\
         strategy = 'spread'\n\
         ci_priority_boost = 10\n\
         age_threshold_ms = 60000\n\
         [placement.owners.sergey]\n\
         priority_boost = 50\n\
         max_cpus = 8\n",
    )
    .unwrap()
}

fn make_job(
    base: &Job,
    id: &str,
    owner: Option<&str>,
    priority: Option<i32>,
    submitted_ms: u64,
) -> Job {
    let mut job = base.clone();
    job.id = id.into();
    job.source = Source {
        project: "wrq".into(),
        worktree: "/tmp/wt".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: owner.map(str::to_owned),
    };
    job.name = id.into();
    job.phase = Phase::Queued;
    job.outcome = None;
    job.submitted_ms = submitted_ms;
    job.priority = priority;
    job.held = None;
    job.frozen = false;
    job.ci_freeze_ready = false;
    job.critical = false;
    job.tla = None;
    job.size = None;
    job.forgejo = None;
    job.host = None;
    job
}

fn make_req(id: &str, kind: JobKind, cpus: u32, memory_mib: u64, priority: i32) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind,
        size: (kind == JobKind::Tla).then_some(wrq_core::Size::Small),
        cpus: (kind == JobKind::Container).then_some(cpus),
        memory_mib: (kind == JobKind::Container).then_some(memory_mib),
        priority: Some(priority),
    }
}

#[test]
fn standalone_and_single_host_pool_produce_identical_plan_order_and_actions() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let base = crate::fixtures::basic(dir.path()).unwrap().state.jobs["job-1"].clone();
    let config = host_config_with_placement();
    assert_eq!(config.placement.strategy, PlacementStrategy::Spread);
    assert_eq!(config.placement.ci_priority_boost, 10);
    assert_eq!(
        config
            .placement
            .owners
            .get("sergey")
            .unwrap()
            .priority_boost,
        50
    );

    // Build standalone state.
    let mut standalone = crate::store_tests::state();
    standalone.ledger = Ledger::new(config.clone());
    standalone
        .ledger
        .submit(make_req("run-1", JobKind::Container, 2, 1024, 0))
        .unwrap();
    let _ = standalone.ledger.admit_next();
    let mut running_job = make_job(&base, "run-1", Some("other"), Some(0), 1000);
    running_job.phase = Phase::Running;
    running_job.ci_freeze_ready = true;
    standalone.jobs.insert("run-1".into(), running_job.clone());

    let q_other = make_job(&base, "q-other", Some("other"), Some(10), 2000);
    let q_owner = make_job(&base, "q-owner", Some("sergey"), Some(0), 3000);
    let mut q_tla = make_job(&base, "q-tla", Some("other"), Some(0), 4000);
    q_tla.size = Some(wrq_core::Size::Small);
    standalone.jobs.insert("q-other".into(), q_other.clone());
    standalone.jobs.insert("q-owner".into(), q_owner.clone());
    standalone.jobs.insert("q-tla".into(), q_tla.clone());

    standalone
        .ledger
        .submit(make_req("q-other", JobKind::Container, 2, 1024, 10))
        .unwrap();
    standalone
        .ledger
        .submit(make_req("q-owner", JobKind::Container, 2, 1024, 0))
        .unwrap();
    standalone
        .ledger
        .submit(make_req("q-tla", JobKind::Tla, 4, 2048, 0))
        .unwrap();

    // Build identical 1-host Pool manager state.
    let mut pool_ledger = Ledger::new(config.clone());
    pool_ledger
        .submit(make_req("run-1", JobKind::Container, 2, 1024, 0))
        .unwrap();
    let _ = pool_ledger.admit_next();
    let mut pool = Pool::new(
        vec![PoolHost {
            name: "pve".into(),
            context: "pve".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container, JobKind::Tla, JobKind::Quint],
            accept: None,
            ledger: pool_ledger,
            volumes: BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    for (id, kind, cpus, mem, prio) in [
        ("q-other", JobKind::Container, 2, 1024, 10),
        ("q-owner", JobKind::Container, 2, 1024, 0),
        ("q-tla", JobKind::Tla, 4, 2048, 0),
    ] {
        pool.submit(PoolJob {
            request: make_req(id, kind, cpus, mem, prio),
            name: Some(id.into()),
            platforms: None,
            pinned: None,
            source: None,
            requires_privileged: false,
            volumes: BTreeSet::new(),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            ci: false,
        })
        .unwrap();
    }
    let managed = State {
        pool: Some(pool),
        ledger: Ledger::new(config.clone()),
        jobs: standalone.jobs.clone(),
        ..crate::store_tests::state()
    };

    let loads = BTreeMap::from([("pve".to_owned(), 130u32)]);
    let standalone_plan = plan_state(&standalone, "pve", &loads, &config.placement, 5000);
    let managed_plan = plan_state(&managed, "pve", &loads, &config.placement, 5000);

    // Exact consistency between standalone runner and 1-host pool manager.
    assert_eq!(standalone_plan, managed_plan);
    // Owner boost (+50) puts q-owner ahead of q-other (+10) and q-tla (0).
    assert_eq!(
        standalone_plan.order,
        vec![
            JobId::new("q-owner"),
            JobId::new("q-other"),
            JobId::new("q-tla"),
        ]
    );
    // Live load 130% >= freeze_percent 120% emits Freeze for run-1.
    assert!(standalone_plan.actions.contains(&PlanAction::Freeze {
        host: "pve".into(),
        job: JobId::new("run-1"),
    }));
    // q-owner is placed in TestsPool on pve.
    assert!(standalone_plan.actions.contains(&PlanAction::Place {
        job: JobId::new("q-owner"),
        host: "pve".into(),
        target: PlacementTarget::TestsPool { cpus: 2 },
    }));

    // Also exercise ordered_waiting_ids helper and default (no freeze) config.
    let mut policy = PlacementPolicy::default();
    policy.owners.insert(
        "sergey".into(),
        OwnerPolicy {
            priority_boost: 100,
            ..Default::default()
        },
    );
    let order = ordered_waiting_ids(&managed, "pve", &policy, 5000);
    assert_eq!(order.first(), Some(&JobId::new("q-owner")));
    let standalone_order = ordered_waiting_ids(&standalone, "pve", &policy, 5000);
    assert_eq!(standalone_order, order);
}
