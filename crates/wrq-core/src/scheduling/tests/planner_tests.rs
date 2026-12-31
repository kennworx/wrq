use crate::{
    plan, JobId, JobKind, MachineState, OwnerPolicy, PlacementPolicy, PlacementStrategy,
    PlacementTarget, PlanAction, RunningJob, WaitingJob,
};
use std::collections::{BTreeMap, BTreeSet};

fn machine(host: &str, general: &[u32], tla: &[u32], mem_mib: u64) -> MachineState {
    MachineState {
        host: host.into(),
        available: true,
        general_cpus: general.to_vec(),
        tla_cpus: tla.to_vec(),
        usable_memory_mib: mem_mib,
        lent_pool_active: false,
        live_general_load_pct: 0,
        freeze_threshold_pct: 0,
        thaw_threshold_pct: 0,
        running: Vec::new(),
    }
}

fn waiting(id: &str, kind: JobKind, cpus: u32, mem_mib: u64) -> WaitingJob {
    WaitingJob {
        id: JobId::new(id),
        kind,
        owner: None,
        ci: false,
        critical: false,
        priority: 100,
        cpus,
        memory_mib: mem_mib,
        submitted_ms: 0,
        affinity_hosts: None,
        affinity_cpus: None,
        held: false,
    }
}

#[test]
fn planner_establishes_lent_pool_when_no_models_queued_and_drops_or_reclaims_for_model() {
    let policy = PlacementPolicy::default();
    let m = machine("host1", &[0, 1], &[4, 5, 6, 7], 16_000);
    let jobs = vec![
        waiting("c1", JobKind::Container, 2, 1_000),
        waiting("c2", JobKind::Container, 2, 1_000),
    ];
    let result = plan(&[m.clone()], &jobs, &policy, 1_000);
    assert_eq!(result.order, vec![JobId::new("c1"), JobId::new("c2")]);
    assert_eq!(
        result.actions,
        vec![
            PlanAction::EstablishLentPool {
                host: "host1".into(),
                cpus: vec![4, 5, 6, 7],
            },
            PlanAction::Place {
                job: JobId::new("c1"),
                host: "host1".into(),
                target: PlacementTarget::TestsPool { cpus: 2 },
            },
            PlanAction::Place {
                job: JobId::new("c2"),
                host: "host1".into(),
                target: PlacementTarget::LentPool {
                    cpus: 2,
                    cpu_ids: vec![4, 5, 6, 7],
                },
            },
        ]
    );

    // When a model job arrives and lent pool is empty, DropLentPool is emitted and model is placed.
    let mut active_empty = m.clone();
    active_empty.lent_pool_active = true;
    let model = waiting("m1", JobKind::Tla, 4, 2_000);
    let result = plan(&[active_empty], &[model.clone()], &policy, 2_000);
    assert_eq!(
        result.actions,
        vec![
            PlanAction::DropLentPool {
                host: "host1".into()
            },
            PlanAction::Place {
                job: JobId::new("m1"),
                host: "host1".into(),
                target: PlacementTarget::ExclusiveCpus(vec![4, 5, 6, 7]),
            },
        ]
    );

    // When a borrower is still running on the lent pool, ReclaimLentPool is emitted for the model.
    let mut with_borrower = m;
    with_borrower.lent_pool_active = true;
    with_borrower.running.push(RunningJob {
        id: JobId::new("c2"),
        kind: JobKind::Container,
        owner: None,
        priority: 100,
        critical: false,
        cpus: Vec::new(),
        cpu_demand: 2,
        memory_mib: 1_000,
        on_lent_pool: true,
        frozen: false,
        freeze_ready: false,
        started_ms: 1_000,
    });
    let result = plan(&[with_borrower], &[model], &policy, 3_000);
    assert_eq!(
        result.actions,
        vec![PlanAction::ReclaimLentPool {
            host: "host1".into(),
            borrowers: vec![JobId::new("c2")],
            for_job: JobId::new("m1"),
        }]
    );
}

#[test]
fn planner_ages_at_the_exact_threshold_but_not_after_a_clock_rollback() {
    let policy = PlacementPolicy {
        age_threshold_ms: 500,
        ..PlacementPolicy::default()
    };
    let mut older = waiting("older", JobKind::Container, 1, 1000);
    older.submitted_ms = u64::MAX - 500;
    let mut fresh = waiting("fresh", JobKind::Container, 1, 1000);
    fresh.submitted_ms = u64::MAX;
    fresh.priority += 1;

    let first = older.submitted_ms;
    let jobs = [fresh, older];
    for (now, expected) in [
        (first - 1, "fresh"),
        (u64::MAX - 1, "fresh"),
        (u64::MAX, "older"),
    ] {
        assert_eq!(
            plan(&[], &jobs, &policy, now).order.first(),
            Some(&JobId::new(expected))
        );
    }
    let disabled = PlacementPolicy {
        age_threshold_ms: 0,
        ..policy
    };
    assert_eq!(
        plan(&[], &jobs, &disabled, u64::MAX).order.first(),
        Some(&JobId::new("fresh"))
    );
}

#[test]
fn planner_critical_and_aged_jobs_stop_skip_ahead_without_reserving_cpus() {
    let policy = PlacementPolicy {
        age_threshold_ms: 600_000,
        lend_tla_when_no_models_queued: false,
        ..PlacementPolicy::default()
    };
    let mut m = machine("host1", &[0, 1, 2, 3], &[], 16_000);
    m.running.push(RunningJob {
        id: JobId::new("r1"),
        kind: JobKind::Container,
        owner: None,
        priority: 100,
        critical: false,
        cpus: Vec::new(),
        cpu_demand: 2,
        memory_mib: 1_000,
        on_lent_pool: false,
        frozen: false,
        freeze_ready: false,
        started_ms: 0,
    });

    // 1. Fresh 4-CPU job allows a smaller 2-CPU job to skip ahead.
    let big = waiting("big", JobKind::Container, 4, 1_000);
    let small = waiting("small", JobKind::Container, 2, 1_000);
    let result = plan(&[m.clone()], &[big.clone(), small.clone()], &policy, 10_000);
    assert_eq!(result.actions.len(), 1);
    assert!(matches!(
        &result.actions[0],
        PlanAction::Place { job, .. } if job == &JobId::new("small")
    ));

    // 2. Once `big` ages past threshold, `small` cannot skip ahead.
    let result = plan(
        &[m.clone()],
        &[big.clone(), small.clone()],
        &policy,
        700_000,
    );
    assert!(result.actions.is_empty());

    // 3. A critical job bypasses the aged job and runs immediately on the 2 free CPUs.
    let mut crit = waiting("crit", JobKind::Container, 2, 1_000);
    crit.critical = true;
    crit.priority = 1;
    crit.submitted_ms = 699_000;
    let result = plan(&[m], &[big, small, crit], &policy, 700_000);
    assert_eq!(result.order[0], JobId::new("crit"));
    assert_eq!(
        result.actions,
        vec![PlanAction::Place {
            job: JobId::new("crit"),
            host: "host1".into(),
            target: PlacementTarget::TestsPool { cpus: 2 },
        }]
    );
}

#[test]
fn planner_enforces_owner_limits_affinity_strategies_and_overload_freeze_thaw() {
    let mut owners = BTreeMap::new();
    owners.insert(
        "other".into(),
        OwnerPolicy {
            priority_boost: 0,
            allowed_hosts: Some(BTreeSet::from(["b".into()])),
            denied_hosts: BTreeSet::new(),
            max_cpus: Some(2),
            allowed_cpus: BTreeMap::from([("b".into(), BTreeSet::from([0, 1, 2]))]),
        },
    );
    let policy = PlacementPolicy {
        owners,
        strategy: PlacementStrategy::Pack,
        lend_tla_when_no_models_queued: false,
        ..PlacementPolicy::default()
    };

    let mut a = machine("a", &[0, 1, 2, 3], &[4, 5], 16_000);
    a.freeze_threshold_pct = 90;
    a.thaw_threshold_pct = 75;
    a.live_general_load_pct = 95;
    a.running.push(RunningJob {
        id: JobId::new("victim"),
        kind: JobKind::Container,
        owner: None,
        priority: 50,
        critical: false,
        cpus: Vec::new(),
        cpu_demand: 2,
        memory_mib: 1_000,
        on_lent_pool: false,
        frozen: false,
        freeze_ready: true,
        started_ms: 100,
    });

    let mut b = machine("b", &[0, 1, 2, 3], &[4, 5, 6, 7], 16_000);
    b.freeze_threshold_pct = 90;
    b.thaw_threshold_pct = 75;
    b.live_general_load_pct = 40;
    b.running.push(RunningJob {
        id: JobId::new("thaw-me"),
        kind: JobKind::Container,
        owner: Some("me".into()),
        priority: 100,
        critical: false,
        cpus: Vec::new(),
        cpu_demand: 1,
        memory_mib: 1_000,
        on_lent_pool: false,
        frozen: true,
        freeze_ready: true,
        started_ms: 50,
    });

    let mut other_job = waiting("other-1", JobKind::Container, 2, 1_000);
    other_job.owner = Some("other".into());
    other_job.affinity_cpus = Some(BTreeSet::from([0, 1, 2, 3]));
    let mut other_over_cap = waiting("other-2", JobKind::Container, 1, 1_000);
    other_over_cap.owner = Some("other".into());
    let mut held_job = waiting("held", JobKind::Container, 1, 1_000);
    held_job.held = true;

    let result = plan(
        &[a, b],
        &[other_job, other_over_cap, held_job],
        &policy,
        500,
    );
    assert!(result.actions.contains(&PlanAction::Freeze {
        host: "a".into(),
        job: JobId::new("victim"),
    }));
    assert!(result.actions.contains(&PlanAction::Unfreeze {
        host: "b".into(),
        job: JobId::new("thaw-me"),
    }));
    assert!(result.actions.contains(&PlanAction::Place {
        job: JobId::new("other-1"),
        host: "b".into(),
        target: PlacementTarget::TestsPool { cpus: 2 },
    }));
    assert!(!result.actions.iter().any(|action| matches!(
        action,
        PlanAction::Place { job, .. } if job == &JobId::new("other-2") || job == &JobId::new("held")
    )));
}

#[test]
fn planner_picks_non_contiguous_tla_cpus_and_spread_strategy() {
    let policy = PlacementPolicy {
        strategy: PlacementStrategy::Spread,
        lend_tla_when_no_models_queued: false,
        ..PlacementPolicy::default()
    };
    let mut a = machine("a", &[0, 1], &[2, 3, 5, 6], 16_000);
    a.running.push(RunningJob {
        id: JobId::new("busy"),
        kind: JobKind::Container,
        owner: None,
        priority: 100,
        critical: false,
        cpus: Vec::new(),
        cpu_demand: 1,
        memory_mib: 4_000,
        on_lent_pool: false,
        frozen: false,
        freeze_ready: false,
        started_ms: 0,
    });
    let b = machine("b", &[0, 1], &[2, 3], 16_000);

    let mut model = waiting("m-split", JobKind::Tla, 3, 2_000);
    model.affinity_hosts = Some(BTreeSet::from(["a".into()]));
    let container = waiting("c-spread", JobKind::Container, 1, 1_000);

    let result = plan(&[a, b], &[model, container], &policy, 100);
    assert!(result.actions.contains(&PlanAction::Place {
        job: JobId::new("m-split"),
        host: "a".into(),
        target: PlacementTarget::ExclusiveCpus(vec![2, 3, 5]),
    }));
    assert!(result.actions.contains(&PlanAction::Place {
        job: JobId::new("c-spread"),
        host: "b".into(),
        target: PlacementTarget::TestsPool { cpus: 1 },
    }));
}

#[test]
fn placement_engine_policy_and_events_cover_accessors_and_transitions() {
    use crate::{
        HostConfig, PlacementEffect, PlacementEngine, PlacementEvent, Pool, PoolHost, PoolJob,
    };

    let parsed: PlacementPolicy = serde_json::from_str("{}").unwrap();
    assert!(parsed.lend_tla_when_no_models_queued);

    let cfg = HostConfig::parse(
        "[cpus]\ngeneral = [0, 1]\ntla = [2, 3]\n[memory]\ntotal = \"16GiB\"\nreserve = \"2GiB\"\n",
    )
    .unwrap();
    let make_host = |name: &str| PoolHost {
        name: name.into(),
        context: name.into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla, JobKind::Quint],
        accept: None,
        ledger: crate::Ledger::new(cfg.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let pool = Pool::new(vec![make_host("a"), make_host("b")], 100).unwrap();
    let mut engine = PlacementEngine::new(pool);
    assert_eq!(engine.pool().hosts.len(), 2);
    assert!(engine.policy().lend_tla_when_no_models_queued);

    let mut policy = PlacementPolicy::default();
    policy.owners.insert(
        "bob".into(),
        OwnerPolicy {
            priority_boost: 10,
            allowed_hosts: None,
            denied_hosts: BTreeSet::from(["a".into()]),
            max_cpus: Some(2),
            allowed_cpus: BTreeMap::new(),
        },
    );
    assert_eq!(
        engine.step(PlacementEvent::SetPolicy(policy)).unwrap(),
        PlacementEffect::PolicyUpdated
    );

    let make_job = |id: &str, cpus: u32| PoolJob {
        request: crate::JobRequest {
            id: JobId::new(id),
            kind: JobKind::Container,
            priority: Some(100),
            cpus: Some(cpus),
            memory_mib: Some(1024),
            size: None,
        },
        name: None,
        source: None,
        platforms: None,
        volumes: BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    };

    assert_eq!(
        engine
            .step(PlacementEvent::Submit(make_job("plain", 1)))
            .unwrap(),
        PlacementEffect::Submitted {
            id: JobId::new("plain")
        }
    );
    assert_eq!(
        engine
            .step(PlacementEvent::SubmitOwned {
                job: make_job("bob-1", 2),
                owner: Some("bob".into()),
            })
            .unwrap(),
        PlacementEffect::Submitted {
            id: JobId::new("bob-1")
        }
    );
    assert!(!engine.allows(&JobId::new("bob-1"), "a"));
    assert!(engine.allows(&JobId::new("bob-1"), "b"));

    assert!(matches!(
        engine.step(PlacementEvent::Admit).unwrap(),
        PlacementEffect::Admitted { .. }
    ));
    assert_eq!(
        engine
            .step(PlacementEvent::SetHostAvailable {
                host: "a".into(),
                available: false,
            })
            .unwrap(),
        PlacementEffect::HostAvailabilityChanged {
            host: "a".into(),
            available: false,
        }
    );
    assert_eq!(
        engine
            .step(PlacementEvent::SetHostAvailable {
                host: "missing".into(),
                available: false,
            })
            .unwrap(),
        PlacementEffect::NoOp
    );
    assert_eq!(
        engine
            .step(PlacementEvent::Cancel {
                id: JobId::new("plain")
            })
            .unwrap(),
        PlacementEffect::Cancelled {
            id: JobId::new("plain")
        }
    );
    assert_eq!(
        engine
            .step(PlacementEvent::Cancel {
                id: JobId::new("unknown")
            })
            .unwrap(),
        PlacementEffect::NoOp
    );
    assert_eq!(
        engine
            .step(PlacementEvent::Finish {
                id: JobId::new("bob-1")
            })
            .unwrap(),
        PlacementEffect::Finished {
            id: JobId::new("bob-1")
        }
    );
    assert_eq!(
        engine
            .step(PlacementEvent::Finish {
                id: JobId::new("unknown")
            })
            .unwrap(),
        PlacementEffect::NoOp
    );
    assert!(matches!(
        engine
            .step(PlacementEvent::RefreshReservations {
                now_ms: 10_000,
                ready_since_ms: 0,
            })
            .unwrap(),
        PlacementEffect::ReservationsRefreshed { .. }
    ));

    // Cover PlacementEngine::running_cpus_by_owner with a running owned job + cap check.
    let mut cap_policy = PlacementPolicy::default();
    cap_policy.owners.insert(
        "alice".into(),
        OwnerPolicy {
            max_cpus: Some(2),
            ..OwnerPolicy::default()
        },
    );
    assert_eq!(
        engine.step(PlacementEvent::SetPolicy(cap_policy)).unwrap(),
        PlacementEffect::PolicyUpdated
    );
    engine
        .step(PlacementEvent::SubmitOwned {
            job: make_job("a-1", 2),
            owner: Some("alice".into()),
        })
        .unwrap();
    assert!(matches!(
        engine.step(PlacementEvent::Admit).unwrap(),
        PlacementEffect::Admitted { .. }
    ));
    engine
        .step(PlacementEvent::SubmitOwned {
            job: make_job("a-2", 2),
            owner: Some("alice".into()),
        })
        .unwrap();
    assert!(!engine.allows(&JobId::new("a-2"), "b"));
    assert_eq!(
        engine.step(PlacementEvent::Admit).unwrap(),
        PlacementEffect::NoOp
    );

    // Cover all arms of merge_cpu_filters in planner.
    let a: BTreeSet<u32> = [0, 1, 2].into_iter().collect();
    let b: BTreeSet<u32> = [1, 2, 3].into_iter().collect();
    assert_eq!(crate::planner::merge_cpu_filters(None, None), None);
    assert_eq!(
        crate::planner::merge_cpu_filters(Some(&a), None),
        Some(a.clone())
    );
    assert_eq!(
        crate::planner::merge_cpu_filters(None, Some(&b)),
        Some(b.clone())
    );
    assert_eq!(
        crate::planner::merge_cpu_filters(Some(&a), Some(&b)),
        Some([1, 2].into_iter().collect())
    );
}
