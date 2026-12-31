use crate::{
    CpuFacts, CpuPolicy, CpuTopology, CpuTopologySource, HostConfig, JobId, JobKind, JobRequest,
    Ledger,
};

pub(super) fn topology() -> CpuTopology {
    let cores: Vec<_> = (0..32)
        .map(|i| {
            if i < 16 {
                (i / 2).to_string()
            } else {
                i.to_string()
            }
        })
        .collect();
    let siblings: Vec<_> = (0..32)
        .map(|i| {
            if i < 16 {
                format!("{}-{}", i / 2 * 2, i / 2 * 2 + 1)
            } else {
                i.to_string()
            }
        })
        .collect();
    let facts: Vec<_> = cores
        .iter()
        .zip(&siblings)
        .enumerate()
        .map(|(i, (core, sibling))| CpuFacts {
            id: u32::try_from(i).unwrap(),
            core_id: Some(core),
            thread_siblings_list: Some(sibling),
        })
        .collect();
    let mut result = CpuTopology::parse(Some("0-15"), Some("16-31"), &facts).unwrap();
    result.source = CpuTopologySource::Sysfs;
    result
}

fn ledger(policy: CpuPolicy, named: bool, with_topology: bool) -> Ledger {
    let text = match policy {
        CpuPolicy::Any => "any",
        CpuPolicy::PreferPerformance => "prefer-performance",
        CpuPolicy::PreferEfficiency => "prefer-efficiency",
        CpuPolicy::RequirePerformance => "require-performance",
        CpuPolicy::RequireEfficiency => "require-efficiency",
    };
    let setting = if named {
        format!("[cpus.jobs]\ngate='{text}'")
    } else {
        format!("policy='{text}'")
    };
    let config = HostConfig::parse(&format!(
        "[cpus]\ntla=[{}]\ngeneral=[]\nmix={}\n{setting}\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=32",
        (0..32).map(|i| i.to_string()).collect::<Vec<_>>().join(","),
        policy == CpuPolicy::Any
    ))
    .unwrap();
    let mut ledger = Ledger::new(config);
    if with_topology {
        ledger.observe_topology(Some(topology()));
    }
    ledger
}

fn job(id: &str, cpus: u32) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(128),
        size: None,
    }
}

#[test]
fn host_settings_parse_all_policies_and_reject_unknown_values() {
    use crate::{CpuKind, KindPolicy};
    let default =
        HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='8GiB'\nreserve='1GiB'")
            .unwrap();
    assert_eq!(default.cpu_policy, CpuPolicy::Any);
    assert!(default.cpu_mix);
    for (name, expected) in [
        ("any", KindPolicy::Any),
        (
            "prefer-performance",
            KindPolicy::Prefer(CpuKind::Performance),
        ),
        ("prefer-efficiency", KindPolicy::Prefer(CpuKind::Efficiency)),
        (
            "require-performance",
            KindPolicy::Require(CpuKind::Performance),
        ),
        (
            "require-efficiency",
            KindPolicy::Require(CpuKind::Efficiency),
        ),
    ] {
        let text = format!(
            "[cpus]\ntla=[]\ngeneral=[0,1]\npolicy='{name}'\nmix=false\n[cpus.jobs]\ngate='{name}'\n[memory]\ntotal='8GiB'\nreserve='1GiB'"
        );
        let config = HostConfig::parse(&text).unwrap();
        assert_eq!(config.cpu_policy.kind_policy(), expected);
        assert_eq!(config.cpu_jobs["gate"].kind_policy(), expected);
        assert!(!config.cpu_mix);
    }
    for text in ["policy='invalid'", "[cpus.jobs]\ngate='invalid'"] {
        let input = format!(
            "[cpus]\ntla=[]\ngeneral=[0,1]\n{text}\n[memory]\ntotal='8GiB'\nreserve='1GiB'"
        );
        let error = HostConfig::parse(&input).unwrap_err().to_string();
        assert!(error.contains("cpus"), "{error}");
        assert!(
            error.contains(if text.starts_with("policy") {
                "policy"
            } else {
                "gate"
            }),
            "{error}"
        );
    }
}

#[test]
fn job_name_override_applies_only_to_its_name() {
    let mut ledger = ledger(CpuPolicy::RequireEfficiency, true, true);
    ledger.submit_named(job("other", 1), Some("other")).unwrap();
    assert_eq!(ledger.admit_next().unwrap().cpus, vec![0, 1]);
    ledger.submit_named(job("gate", 1), Some("gate")).unwrap();
    assert!(ledger.admit_next().is_none());
}

#[test]
fn job_name_selects_policy_and_whole_cores() {
    let mut ledger = ledger(CpuPolicy::PreferPerformance, true, true);
    ledger.submit_named(job("first", 7), Some("gate")).unwrap();
    assert_eq!(
        ledger.admit_next().unwrap().cpus,
        (0..8).collect::<Vec<_>>()
    );
    assert_eq!(
        ledger.rounding_notice(&JobId::new("first")),
        Some("rounded up from 7 to 8 CPUs (4 cores)")
    );
    let restored: Ledger =
        serde_norway::from_str(&serde_norway::to_string(&ledger).unwrap()).unwrap();
    assert_eq!(
        restored.rounding_notice(&JobId::new("first")),
        ledger.rounding_notice(&JobId::new("first"))
    );
    ledger.submit_named(job("second", 8), Some("gate")).unwrap();
    assert_eq!(
        ledger.admit_next().unwrap().cpus,
        (8..16).collect::<Vec<_>>()
    );
}

#[test]
fn admission_records_only_actual_whole_core_rounding() {
    let mut odd = ledger(CpuPolicy::PreferPerformance, false, true);
    odd.submit_named(job("odd", 3), Some("gate")).unwrap();
    let admitted = odd.admit_next().unwrap();
    assert_eq!(admitted.cpu_rounded_from, Some(3));
    assert_eq!(admitted.cpu_count(), 4);
    let encoded = serde_norway::to_string(&admitted).unwrap();
    let decoded: crate::Admission = serde_norway::from_str(&encoded).unwrap();
    assert_eq!(decoded.cpu_rounded_from, Some(3));
    let mut one = ledger(CpuPolicy::PreferPerformance, false, true);
    one.submit_named(job("one", 1), None).unwrap();
    let admitted = one.admit_next().unwrap();
    assert_eq!(
        (admitted.cpu_rounded_from, admitted.cpu_count()),
        (Some(1), 2)
    );
    let mut even = ledger(CpuPolicy::PreferPerformance, false, true);
    even.submit_named(job("even", 4), None).unwrap();
    let even = even.admit_next().unwrap();
    assert_eq!(even.cpu_rounded_from, None);
    let legacy = serde_norway::to_string(&even).unwrap();
    assert!(!legacy.contains("cpu_rounded_from"));
    let decoded: crate::Admission = serde_norway::from_str(&legacy).unwrap();
    assert_eq!(decoded.cpu_rounded_from, None);
    let mut no_topology = ledger(CpuPolicy::PreferPerformance, false, false);
    no_topology.submit_named(job("old", 3), None).unwrap();
    assert_eq!(no_topology.admit_next().unwrap().cpu_rounded_from, None);
}

#[test]
fn exclusive_loan_waits_when_all_matching_cores_are_held() {
    let mut ledger = ledger(CpuPolicy::RequirePerformance, false, true);
    ledger.submit_named(job("first", 16), Some("gate")).unwrap();
    assert_eq!(
        ledger.admit_next().unwrap().cpus,
        (0..16).collect::<Vec<_>>()
    );
    ledger.submit_named(job("next", 8), Some("gate")).unwrap();
    assert!(ledger.admit_next().is_none());
    assert_eq!(
        ledger.waiting_reason(&JobId::new("next")).as_deref(),
        Some("the tests pool (0 of 0 CPUs admitted)")
    );
}

#[test]
fn pool_keeps_the_job_name_for_host_policy_and_wait_reasons() {
    use crate::{Pool, PoolHost, PoolJob};
    let host = PoolHost {
        name: "host1".into(),
        context: "default".into(),
        container: "runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: ledger(CpuPolicy::RequirePerformance, true, true),
        volumes: Default::default(),
        available: true,
    };
    let mut pool = Pool::new(vec![host], 0).unwrap();
    let queued = |id, cpus| PoolJob {
        source: None,
        name: Some("gate".into()),
        request: job(id, cpus),
        platforms: None,
        volumes: Default::default(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    };
    pool.submit(queued("first", 16)).unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.cpus,
        (0..16).collect::<Vec<_>>()
    );
    let mut old = queued("next", 8);
    old.name = None;
    pool.submit(old).unwrap();
    pool.restore_waiting_name(&JobId::new("next"), "gate");
    let pool: Pool = serde_norway::from_str(&serde_norway::to_string(&pool).unwrap()).unwrap();
    assert_eq!(
        pool.waiting_reason("host1", &JobId::new("next")).as_deref(),
        Some("the tests pool (0 of 0 CPUs admitted)")
    );
}

#[test]
fn missing_topology_and_default_keep_the_current_choice() {
    for with_topology in [false, true] {
        let mut ledger = ledger(CpuPolicy::Any, false, with_topology);
        ledger.submit_named(job("first", 7), Some("gate")).unwrap();
        assert_eq!(
            ledger.admit_next().unwrap().cpus,
            (0..if with_topology { 8 } else { 7 }).collect::<Vec<_>>()
        );
        ledger.submit_named(job("next", 32), Some("gate")).unwrap();
        assert_eq!(
            ledger.waiting_reason(&JobId::new("next")).as_deref(),
            Some("the tests pool (0 of 0 CPUs admitted)")
        );
    }
}
