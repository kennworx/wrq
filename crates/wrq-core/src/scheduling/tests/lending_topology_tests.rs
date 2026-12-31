use crate::{HostConfig, JobId, JobKind, JobRequest, Ledger, Size};

fn hybrid_ledger(cap: u32, mix: bool, with_topology: bool) -> Ledger {
    let config = HostConfig::parse(&format!("[cpus]\ntla=[4,5,6,7,8,9,10,11,12,13,14,15]\ngeneral=[16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31]\nmix={mix}\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus={cap}\n[sizes.small]\ncpus=1\nmemory='1GiB'\nmay_borrow=false")).unwrap();
    let mut ledger = Ledger::new(config);
    if with_topology {
        ledger.observe_topology(Some(crate::ledger_topology_tests::topology()));
    }
    ledger
}
fn container(id: &str, count: u32) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(count),
        memory_mib: Some(128),
        size: None,
    }
}
fn start(ledger: &mut Ledger, request: JobRequest) -> crate::Admission {
    ledger.submit(request).unwrap();
    ledger.admit_next().unwrap()
}
fn tla() -> JobRequest {
    JobRequest {
        id: JobId::new("model"),
        kind: JobKind::Tla,
        priority: None,
        cpus: None,
        memory_mib: None,
        size: Some(Size::Small),
    }
}

// r[verify sched.lent-pool]
#[test]
fn lent_pool_respects_required_core_kind() {
    let mut config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[4,5,6,7]\ngeneral=[16,17]\npolicy='require-efficiency'\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n").unwrap();
    let mut ledger = Ledger::new(config.clone());
    ledger.observe_topology(Some(crate::ledger_topology_tests::topology()));
    start(&mut ledger, container("fill", 2));
    ledger.submit(container("borrower", 2)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert!(ledger
        .waiting_reason(&JobId::new("borrower"))
        .unwrap()
        .contains("lent pool: CPU kind not eligible"));
    config.cpu_policy = crate::CpuPolicy::RequirePerformance;
    ledger.reload(config);
    assert!(ledger.admit_next().unwrap().tests_pool.unwrap().lent);
}

#[test]
fn lent_cpus_are_whole_performance_cores() {
    let mut ledger = hybrid_ledger(12, false, true);
    start(&mut ledger, container("fill", 16));
    let admission = start(&mut ledger, container("borrower", 8));
    assert_eq!(admission.cpus, (4..12).collect::<Vec<_>>());
    assert_eq!(admission.borrowed, admission.cpus);
    let mut partial = hybrid_ledger(12, false, true);
    let pool = start(&mut partial, container("fill", 12));
    let admission = start(&mut partial, container("borrower", 8));
    assert_eq!(admission.cpus, (4..12).collect::<Vec<_>>());
    assert_eq!(admission.borrowed, admission.cpus);
    assert_eq!(partial.running()[0], pool);
}

#[test]
fn a_tla_thread_makes_its_sibling_unlendable() {
    for mix in [false, true] {
        let mut ledger = hybrid_ledger(12, mix, true);
        start(&mut ledger, container("fill", 16));
        assert_eq!(start(&mut ledger, tla()).cpus, vec![4]);
        let admission = start(&mut ledger, container("borrower", 8));
        assert_eq!(admission.cpus, (6..14).collect::<Vec<_>>());
        assert!(!admission.cpus.contains(&5));
    }
}

#[test]
fn insufficient_whole_cores_keep_the_job_waiting() {
    let mut ledger = hybrid_ledger(12, false, true);
    start(&mut ledger, container("fill", 16));
    start(&mut ledger, tla());
    ledger.submit(container("borrower", 12)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert_eq!(
        ledger.waiting_reason(&JobId::new("borrower")).as_deref(),
        Some("the tests pool (16 of 16 CPUs admitted)")
    );
}

// r[verify sched.loan-topology]
#[test]
fn odd_lending_rounds_up_and_cap_counts_the_full_core() {
    let mut ledger = hybrid_ledger(8, false, true);
    start(&mut ledger, container("fill", 16));
    let admission = start(&mut ledger, container("borrower", 7));
    assert_eq!(admission.cpus, (4..12).collect::<Vec<_>>());
    assert_eq!(
        ledger.rounding_notice(&JobId::new("borrower")),
        Some("rounded up from 7 to 8 CPUs (4 cores)")
    );
    let mut limited = hybrid_ledger(7, false, true);
    start(&mut limited, container("fill", 16));
    limited.submit(container("borrower", 7)).unwrap();
    assert!(limited.admit_next().is_none());
    assert!(limited
        .waiting_reason(&JobId::new("borrower"))
        .unwrap()
        .contains("the tests pool (16 of 16 CPUs admitted)"));
}

#[test]
fn a_waiting_tla_job_blocks_topology_aware_lending() {
    let mut ledger = hybrid_ledger(12, false, true);
    start(&mut ledger, container("fill", 16));
    ledger.submit(tla()).unwrap();
    assert!(ledger.hold(&JobId::new("model")));
    ledger.submit(container("borrower", 8)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert_eq!(
        ledger.waiting_reason(&JobId::new("borrower")).as_deref(),
        Some("the tests pool (16 of 16 CPUs admitted)")
    );
}

#[test]
fn full_tests_pool_keeps_its_waiting_reason() {
    let config = HostConfig::parse("[cpus]\ntla=[4,5,6,7,8,9,10,11,12,13,14,15]\ngeneral=[16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=2\n").unwrap();
    let mut ledger = Ledger::new(config);
    ledger.observe_topology(Some(crate::ledger_topology_tests::topology()));
    start(&mut ledger, container("fill", 16));
    ledger.submit(container("borrower", 8)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert_eq!(
        ledger.waiting_reason(&JobId::new("borrower")).as_deref(),
        Some("the tests pool (16 of 16 CPUs admitted)")
    );
}

#[test]
fn earlier_borrowers_reduce_the_whole_core_cap() {
    let mut ledger = hybrid_ledger(10, false, true);
    start(&mut ledger, container("fill", 16));
    assert_eq!(
        start(&mut ledger, container("first", 4)).borrowed,
        vec![4, 5, 6, 7]
    );
    ledger.submit(container("next", 8)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert!(ledger
        .waiting_reason(&JobId::new("next"))
        .unwrap()
        .contains("the tests pool (16 of 16 CPUs admitted)"));
}

// r[verify sched.loan-topology]
#[test]
fn an_efficiency_cpu_is_not_lent_from_the_tla_side() {
    let config = HostConfig::parse("[cpus]\ntla=[16,17,18,19]\ngeneral=[0,1,2,3]\nmix=false\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=4").unwrap();
    let mut ledger = Ledger::new(config);
    ledger.observe_topology(Some(crate::ledger_topology_tests::topology()));
    start(&mut ledger, container("fill", 4));
    ledger.submit(container("next", 1)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert!(ledger
        .waiting_reason(&JobId::new("next"))
        .unwrap()
        .contains("the tests pool (4 of 4 CPUs admitted)"));
}

#[test]
fn required_performance_may_borrow_when_the_tests_pool_is_full() {
    let mut ledger = hybrid_ledger(12, false, true);
    let mut config = ledger.config().clone();
    config.cpu_policy = crate::CpuPolicy::RequirePerformance;
    ledger.reload(config);
    start(&mut ledger, container("fill", 16));
    let admission = start(&mut ledger, container("gate", 8));
    assert_eq!(admission.cpus, (4..12).collect::<Vec<_>>());
    assert_eq!(admission.borrowed, admission.cpus);
}

// r[verify sched.loan-topology]
#[test]
fn without_topology_the_lending_choice_remains_unchanged() {
    let mut ledger = hybrid_ledger(4, true, false);
    start(&mut ledger, container("fill", 16));
    let admission = start(&mut ledger, container("borrower", 4));
    assert_eq!(admission.cpus, vec![4, 5, 6, 7]);
    let mut unknown = hybrid_ledger(4, true, false);
    let mut topology = crate::ledger_topology_tests::topology();
    topology.source = crate::CpuTopologySource::Unknown;
    unknown.observe_topology(Some(topology));
    start(&mut unknown, container("fill", 16));
    assert_eq!(
        start(&mut unknown, container("borrower", 4)).cpus,
        admission.cpus
    );
}
