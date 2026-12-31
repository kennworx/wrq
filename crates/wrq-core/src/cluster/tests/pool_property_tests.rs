use super::{Pool, PoolHost, PoolJob};
use crate::{Admission, HostConfig, JobId, JobKind, JobRequest, Ledger, Side, Size};
use proptest::prelude::*;
use proptest::test_runner::TestCaseResult;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

const KINDS: [JobKind; 3] = [JobKind::Container, JobKind::Tla, JobKind::Quint];
const PLATFORMS: [&str; 2] = ["linux/amd64", "linux/arm64"];
const MAX_HOSTS: usize = 5;

// Small ledgers with the tests pool and exclusive model CPUs, without lending or overbooking.
static CONFIGS: LazyLock<[HostConfig; 4]> = LazyLock::new(|| {
    [("2", 2), ("2,3", 3), ("2,3,4", 4), ("2,3,4,5", 5)].map(|(general, total)| {
        HostConfig::parse(&format!(
            "[cpus]\ntla=[0,1]\ngeneral=[{general}]\n[memory]\ntotal='{total}GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='2GiB'\nmay_borrow=false"
        ))
        .unwrap()
    })
});

fn host_name(index: usize) -> String {
    format!("host-{index}")
}

fn host_strategy() -> impl Strategy<Value = PoolHost> {
    (
        0..4usize,
        0..2usize,
        0..8u8,
        any::<bool>(),
        0..4u8,
        any::<bool>(),
    )
        .prop_map(|(config, platform, kinds, privileged, available, warm)| {
            let mut config = CONFIGS[config].clone();
            config.allow_privileged = privileged;
            PoolHost {
                name: String::new(), // Assigned by position so generated hosts are unique.
                context: "default".into(),
                container: "wrq-runner".into(),
                platform: PLATFORMS[platform].into(),
                kinds: KINDS
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, kind)| (kinds & (1 << i) != 0).then_some(kind))
                    .collect(),
                accept: None,
                ledger: Ledger::new(config),
                volumes: if warm {
                    BTreeSet::from(["project/cache".into()])
                } else {
                    BTreeSet::new()
                },
                available: available != 0,
            }
        })
}

fn hosts(min: usize) -> impl Strategy<Value = Vec<PoolHost>> {
    proptest::collection::vec(host_strategy(), min..=MAX_HOSTS).prop_map(|mut hosts| {
        for (i, host) in hosts.iter_mut().enumerate() {
            host.name = host_name(i);
        }
        hosts
    })
}

fn job_strategy() -> impl Strategy<Value = (PoolJob, BTreeSet<String>)> {
    (
        0..3usize,
        1..=5u32,
        1..=8u64,
        1..4u8,
        prop_oneof![3 => Just(None), 1 => (0..MAX_HOSTS).prop_map(Some)],
        any::<bool>(),
        any::<bool>(),
        prop::collection::btree_set(0..MAX_HOSTS, 0..=MAX_HOSTS),
    )
        .prop_map(
            |(kind, cpus, memory, platforms, pin, privileged, warm, accepted)| {
                let kind = KINDS[kind];
                let container = kind == JobKind::Container;
                let job = PoolJob {
                    source: None,
                    request: JobRequest {
                        id: JobId::new("target"),
                        kind,
                        priority: None,
                        cpus: container.then_some(cpus),
                        memory_mib: container.then_some(memory * 512),
                        size: (!container).then_some(Size::Small),
                    },
                    name: None,
                    // Explicit contracts stay valid when another platform joins the pool.
                    platforms: Some(
                        PLATFORMS
                            .into_iter()
                            .enumerate()
                            .filter(|(i, _)| platforms & (1 << i) != 0)
                            .map(|(_, platform)| platform.to_owned())
                            .collect(),
                    ),
                    volumes: if warm {
                        BTreeSet::from(["project/cache".into()])
                    } else {
                        BTreeSet::new()
                    },
                    pinned: pin.map(host_name),
                    tmpfs_mib: 0,
                    log_reserve_mib: 0,
                    requires_privileged: container && privileged,
                    ci: false,
                };
                (job, accepted.into_iter().map(host_name).collect())
            },
        )
}

// Independent checks on fixture inputs. More than one may hold; the explanation need not
// report them in any particular rule order, but the one it names must actually apply.
fn exclusions(host: &PoolHost, job: &PoolJob) -> Vec<String> {
    let config = host.ledger.config();
    let mut reasons = Vec::new();
    if let Some(pin) = job.pinned.as_ref().filter(|pin| *pin != &host.name) {
        reasons.push(format!("pinned to {pin}"));
    }
    if !host.kinds.contains(&job.request.kind) {
        reasons.push("kind not supported".into());
    }
    if job.request.kind == JobKind::Container
        && !job.platforms.as_ref().unwrap().contains(&host.platform)
    {
        reasons.push(format!("platform {} not supported", host.platform));
    }
    if job.requires_privileged && !config.allow_privileged {
        reasons.push("host allow_privileged = true required".into());
    }
    if job
        .request
        .cpus
        .is_some_and(|cpus| cpus as usize > config.home(Side::General).len())
    {
        reasons.push("cpus".into());
    }
    // Small model jobs always have one home CPU in these fixtures and need 2 GiB.
    if job.request.memory_mib.unwrap_or(2048) > config.usable_memory_mib() {
        reasons.push("memory".into());
    }
    if !host.available {
        reasons.push("runner unavailable".into());
    }
    reasons
}

fn check_reservations(pool: &Pool, placed: &BTreeMap<String, Vec<Admission>>) -> TestCaseResult {
    for host in pool.hosts.values() {
        let live = placed.get(&host.name).map_or(&[][..], Vec::as_slice);
        let running = host.ledger.running();
        prop_assert!(
            running.len() == live.len() && live.iter().all(|admission| running.contains(admission)),
            "{} ledger reservations differ from live placements: ledger={:?}, placements={:?}",
            host.name,
            running,
            live,
        );
        let config = host.ledger.config();
        let mut free: BTreeSet<_> = config.home(Side::Tla).iter().copied().collect();
        let mut shared = 0;
        let mut memory = 0;
        for admission in live {
            for cpu in &admission.cpus {
                prop_assert!(
                    free.remove(cpu),
                    "{} reserved CPU {cpu} twice or outside its exclusive CPUs",
                    host.name
                );
            }
            if let Some(share) = &admission.tests_pool {
                shared += share.cpus as usize;
            }
            memory += admission.memory_mib;
        }
        prop_assert!(
            shared <= config.home(Side::General).len(),
            "{} reserved too many tests shares",
            host.name
        );
        prop_assert!(
            memory <= config.usable_memory_mib(),
            "{} reserved too much memory",
            host.name
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    // 2,048 cases, bounded to five empty ledgers and one job each to stay below 5 s in the gate.
    #[test]
    fn pool_property_eligibility_filter_and_waiting_reason(
        mut hosts in hosts(2), (job, accepted) in job_strategy(), margin in 0..=1000u64,
    ) {
        let additional = hosts.pop().unwrap();
        let mut pool = Pool::new(hosts, margin).unwrap();
        // An already queued job may have no eligible host after a config or contact change.
        pool.waiting.push(job.clone());
        let mut excluded: BTreeMap<_, _> = pool.hosts.values()
            .map(|host| (host.name.as_str(), exclusions(host, &job)))
            .collect();
        let can_run = excluded.values().any(Vec::is_empty);
        let can_run_with_filter = excluded.iter().any(|(name, reasons)| {
            reasons.is_empty() && accepted.contains(*name)
        });
        let reason = pool.waiting_view(&[]).no_host_reason(0);
        prop_assert_eq!(reason.is_none(), can_run);
        if let Some(reason) = reason {
            let details = reason.strip_prefix("no host can run it: ").unwrap();
            for detail in details.split("; ") {
                let (host, rule) = detail.split_once(": ").unwrap();
                let rules = excluded.remove(host);
                prop_assert!(rules.is_some_and(|rules| rules.iter().any(|valid| valid == rule)),
                    "unexpected exclusion: {detail}", detail = detail);
            }
            prop_assert!(excluded.is_empty(), "missing host explanations: {:?}", excluded.keys());
        }
        prop_assert_eq!(pool.clone().admit_next(|_| true).is_some(), can_run);
        let admit = |pool: &mut Pool| pool.admit_selected_on(|_, host| accepted.contains(host), |_, _| true);
        let result = admit(&mut pool.clone());
        prop_assert_eq!(result.is_some(), can_run_with_filter);
        if let Some(result) = result {
            prop_assert_eq!(&result.admission.id, &job.request.id);
            prop_assert!(accepted.contains(&result.host));
            prop_assert!(exclusions(&pool.hosts[&result.host], &job).is_empty());
            pool.hosts.insert(additional.name.clone(), additional);
            prop_assert!(admit(&mut pool).is_some(), "adding a host made the job unplaceable");
        }
    }

    // 2,048 cases, bounded to five hosts and ten jobs each to stay below 5 s in the gate.
    #[test]
    fn pool_property_reservations_and_determinism(
        mut hosts in hosts(1), jobs in prop::collection::vec(job_strategy(), 1..=10),
        margin in 0..=1000u64,
    ) {
        let mut pool = Pool::new(hosts.clone(), margin).unwrap();
        hosts.reverse();
        let mut replay = Pool::new(hosts, margin).unwrap();
        let jobs: BTreeMap<_, _> = jobs.into_iter().enumerate().map(|(i, (mut job, accepted))| {
            job.request.id = JobId::new(format!("job-{i}"));
            let submitted = pool.submit(job.clone()).is_ok();
            assert_eq!(replay.submit(job.clone()).is_ok(), submitted);
            (job.request.id.clone(), (job, accepted))
        }).collect();
        let accepts = |id: &JobId, host: &str| jobs[id].1.contains(host);
        let admit = |pool: &mut Pool| pool.admit_selected_on(accepts, |_, _| true)
            .map(|result| (result.host, result.admission));
        // No job finishes in this trace, so every returned admission is still live.
        let mut placed = BTreeMap::<String, Vec<Admission>>::new();
        loop {
            let next = admit(&mut pool);
            prop_assert_eq!(&next, &admit(&mut replay));
            let Some((name, admission)) = next else { break };
            prop_assert!(accepts(&admission.id, &name));
            let host = &pool.hosts[&name];
            prop_assert!(exclusions(host, &jobs[&admission.id].0).is_empty());
            placed.entry(name).or_default().push(admission);
            check_reservations(&pool, &placed)?;
        }
    }

    // 512 randomized stateful sequences over Ledger (submit, admit, end, cancel, reclaim).
    #[test]
    fn ledger_stateful_invariants(
        lend_as_pool in any::<bool>(),
        ops in prop::collection::vec(0u8..8, 1..=40),
    ) {
        let mut config = HostConfig::parse(&format!(
            "lend_tla_as_pool = {lend_as_pool}\n\
             [memory]\ntotal = '32GiB'\nreserve = '4GiB'\n\
             [cpus]\ntla = [0, 1, 2, 3, 4, 5, 6, 7]\ngeneral = [8, 9, 10, 11]\n\
             [sizes.small]\ncpus = 2\nmemory = '4GiB'\ntime_cap = '5m'\n\
             [sizes.medium]\ncpus = 4\nmemory = '8GiB'\ntime_cap = '30m'\n\
             [sizes.big]\ncpus = 8\nmemory = '16GiB'\ntime_cap = '3h'\n"
        )).unwrap();
        config.lend_tla_as_pool = lend_as_pool;
        let mut ledger = Ledger::new(config);
        let mut next_id = 0usize;
        for op in ops {
            match op {
                0 | 1 => {
                    next_id += 1;
                    let cpus = u32::from(op) + 1;
                    let _ = ledger.submit(container_req(format!("c-{next_id}"), cpus, 2048));
                }
                2 => {
                    next_id += 1;
                    let size = if next_id % 3 == 0 { Size::Medium } else { Size::Small };
                    let _ = ledger.submit(tla_req(format!("t-{next_id}"), size));
                }
                3 | 4 => {
                    let _ = ledger.admit_next();
                }
                5 => {
                    if let Some(id) = ledger.running().first().map(|a| a.id.clone()) {
                        let _ = ledger.finish(&id);
                    }
                }
                6 => {
                    if let Some(id) = ledger.waiting_ids().first().cloned() {
                        let _ = ledger.withdraw(&id);
                    }
                }
                _ => {
                    if let Some(plan) = ledger.next_reclaim() {
                        let _ = ledger.apply_reclaim(&plan);
                    }
                }
            }
            let mut exclusive = BTreeSet::new();
            for running in ledger.running() {
                if running.tests_pool.is_none() {
                    for &cpu in &running.cpus {
                        prop_assert!(exclusive.insert(cpu), "double-booked exclusive CPU {cpu}");
                    }
                }
            }
            prop_assert!(ledger.held_memory_mib() <= ledger.config().usable_memory_mib());
            let waiting: BTreeSet<_> = ledger.waiting_ids().into_iter().collect();
            for running in ledger.running() {
                prop_assert!(
                    !waiting.contains(&running.id),
                    "job {} both waiting and running",
                    running.id
                );
            }
        }
    }
}

fn container_req(id: String, cpus: u32, memory_mib: u64) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(memory_mib),
        size: None,
    }
}

fn tla_req(id: String, size: Size) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Tla,
        priority: None,
        cpus: None,
        memory_mib: None,
        size: Some(size),
    }
}

fn simple_pool_job(request: JobRequest) -> PoolJob {
    PoolJob {
        request,
        name: None,
        source: None,
        platforms: None,
        volumes: BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    }
}

// r[verify sched.model-fit]
// r[verify sched.spread]
#[test]
fn score_for_separates_sides_packs_tla_best_fit_and_rotates_ties() {
    let config = |tla: &str, general: &str| {
        HostConfig::parse(&format!(
            "[memory]\ntotal = '32GiB'\nreserve = '4GiB'\n\
             [cpus]\ntla = {tla}\ngeneral = {general}\n\
             [sizes.small]\ncpus = 2\nmemory = '4GiB'\ntime_cap = '5m'\n\
             [sizes.medium]\ncpus = 4\nmemory = '8GiB'\ntime_cap = '30m'\n\
             [sizes.big]\ncpus = 8\nmemory = '16GiB'\ntime_cap = '3h'\n"
        ))
        .unwrap()
    };
    let make_host = |name: &str, cfg: HostConfig| PoolHost {
        name: name.into(),
        context: name.into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: [JobKind::Container, JobKind::Tla].into(),
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };

    let mut host_a = make_host("a", config("[0,1,2,3]", "[8,9,10,11]"));
    host_a
        .ledger
        .submit(tla_req("tla-a".into(), Size::Medium))
        .unwrap();
    host_a.ledger.admit_next().unwrap();
    let mut host_b = make_host("b", config("[0,1,2,3]", "[8,9,10,11]"));
    host_b
        .ledger
        .submit(container_req("c-b".into(), 2, 1024))
        .unwrap();
    host_b.ledger.admit_next().unwrap();

    let mut pool = Pool::new(vec![host_a, host_b], 0).unwrap();
    pool.submit(simple_pool_job(container_req("c-new".into(), 1, 1024)))
        .unwrap();
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.host, "a");

    let mut host_x = make_host("x", config("[0,1,2,3]", "[8,9]"));
    host_x
        .ledger
        .submit(tla_req("t-x".into(), Size::Small))
        .unwrap();
    host_x.ledger.admit_next().unwrap();
    let host_y = make_host("y", config("[0,1,2,3,4,5,6,7]", "[8,9]"));
    let mut tla_pool = Pool::new(vec![host_x, host_y], 0).unwrap();
    tla_pool
        .submit(simple_pool_job(tla_req("t-small".into(), Size::Small)))
        .unwrap();
    let placed = tla_pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.host, "x");
}

// r[verify sched.memory-target]
#[test]
fn memory_reservation_activates_on_at_most_one_host() {
    let cfg = HostConfig::parse(
        "[memory]\ntotal = '12GiB'\nreserve = '2GiB'\n\
         [cpus]\ntla = [0,1]\ngeneral = [2,3]\n\
         [admission]\nreserve_after = '1m'\nreserve_max = '10m'\n",
    )
    .unwrap();
    let make_host = |name: &str, fill_mib: u64| {
        let mut ledger = Ledger::new(cfg.clone());
        ledger
            .submit(container_req(format!("fill-{name}"), 1, fill_mib))
            .unwrap();
        ledger.admit_next().unwrap();
        PoolHost {
            name: name.into(),
            context: name.into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: [JobKind::Container].into(),
            accept: None,
            ledger,
            volumes: BTreeSet::new(),
            available: true,
        }
    };
    let mut pool = Pool::new(vec![make_host("a", 8 * 1024), make_host("b", 6 * 1024)], 0).unwrap();
    let big = JobId::new("big");
    pool.submit(simple_pool_job(container_req("big".into(), 1, 8 * 1024)))
        .unwrap();
    let changed = pool.refresh_reservations(120_000, |_, _| true, |_, _| Some(0));
    assert!(changed);
    assert!(!pool.hosts["a"].ledger.memory_reservation_active(&big));
    assert!(pool.hosts["b"].ledger.memory_reservation_active(&big));
}
