//! Model-based tests connecting `models/placement/placement.qnt` to the sans-IO
//! `wrq_core::PlacementEngine` + `PlacementPolicy` via `quint-connect`.
#![expect(
    clippy::unwrap_used,
    reason = "integration test assertions panic on unexpected fixture failures"
)]

use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use wrq_core::{
    HostConfig, JobId, JobKind, JobRequest, Ledger, OwnerPolicy, PlacementEngine, PlacementEvent,
    PlacementPolicy, PlacementStrategy, Pool, PoolHost, PoolJob, Size,
};

const MIB_PER_GIB: u64 = 1024;
const JOB_IDS: [&str; 2] = ["j1", "j2"];

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct PlacementModelState {
    waiting: BTreeSet<String>,
    running: BTreeMap<String, BTreeSet<String>>,
    available: BTreeMap<String, bool>,
    tla_used: BTreeMap<String, usize>,
    general_used: BTreeMap<String, usize>,
    mem_used: BTreeMap<String, u64>,
    mem_reserved: BTreeMap<String, BTreeSet<String>>,
}

impl State<PlacementDriver> for PlacementModelState {
    fn from_driver(driver: &PlacementDriver) -> Result<Self> {
        let snap = driver.engine.snapshot();
        let mut running = BTreeMap::new();
        let mut available = BTreeMap::new();
        let mut tla_used = BTreeMap::new();
        let mut general_used = BTreeMap::new();
        let mut mem_used = BTreeMap::new();
        let mut mem_reserved = BTreeMap::new();
        for (name, host) in snap.hosts {
            running.insert(name.clone(), host.running);
            available.insert(name.clone(), host.available);
            tla_used.insert(name.clone(), host.tla_cpus_used);
            general_used.insert(name.clone(), host.general_cpus_used);
            mem_used.insert(name.clone(), host.memory_used_mib / MIB_PER_GIB);
            mem_reserved.insert(name, host.memory_reservations);
        }
        Ok(Self {
            waiting: snap.waiting,
            running,
            available,
            tla_used,
            general_used,
            mem_used,
            mem_reserved,
        })
    }
}

struct PlacementDriver {
    engine: PlacementEngine,
    next_idx: usize,
}

impl Default for PlacementDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl PlacementDriver {
    fn new() -> Self {
        let make_host = |name: &str, tla: &str| {
            let cfg = HostConfig::parse(&format!(
                "[memory]\ntotal = '12GiB'\nreserve = '2GiB'\n\
                 [cpus]\ntla = {tla}\ngeneral = [8, 9]\n\
                 [sizes.small]\ncpus = 2\nmemory = '4GiB'\ntime_cap = '5m'\n\
                 [sizes.medium]\ncpus = 4\nmemory = '8GiB'\ntime_cap = '30m'\n\
                 [sizes.big]\ncpus = 8\nmemory = '16GiB'\ntime_cap = '3h'\n\
                 [admission]\nreserve_after = '1m'\nreserve_max = '10m'\n"
            ))
            .unwrap();
            PoolHost {
                name: name.into(),
                context: name.into(),
                container: "wrq-runner".into(),
                platform: "linux/amd64".into(),
                kinds: [JobKind::Container, JobKind::Tla].into(),
                accept: None,
                ledger: Ledger::new(cfg),
                volumes: BTreeSet::new(),
                available: true,
            }
        };
        let pool = Pool::new(
            vec![make_host("a", "[0, 1]"), make_host("b", "[0, 1, 2, 3]")],
            0,
        )
        .unwrap();
        let mut owners = BTreeMap::new();
        owners.insert(
            "me".into(),
            OwnerPolicy {
                priority_boost: 50,
                allowed_hosts: None,
                denied_hosts: BTreeSet::new(),
                max_cpus: None,
                allowed_cpus: BTreeMap::new(),
            },
        );
        let policy = PlacementPolicy {
            owners,
            others: OwnerPolicy {
                priority_boost: 0,
                allowed_hosts: Some(["b".into()].into()),
                denied_hosts: BTreeSet::new(),
                max_cpus: Some(2),
                allowed_cpus: BTreeMap::new(),
            },
            ci_priority_boost: 100,
            strategy: PlacementStrategy::PerKind,
            lend_tla_when_no_models_queued: true,
            age_threshold_ms: 0,
        };
        Self {
            engine: PlacementEngine::with_policy(pool, policy),
            next_idx: 0,
        }
    }

    fn next_job_id(&mut self) -> JobId {
        let id = JOB_IDS
            .get(self.next_idx)
            .copied()
            .expect("within MAX_JOBS");
        self.next_idx += 1;
        JobId::new(id)
    }

    fn pool_job(request: JobRequest, ci: bool) -> PoolJob {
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
            ci,
        }
    }
}

impl Driver for PlacementDriver {
    type State = PlacementModelState;

    fn step(&mut self, step: &Step) -> Result {
        switch!(step {
            init => {
                *self = Self::new();
            }
            submit_container_step(owner, ci, cpus, mem) => {
                let owner: String = owner;
                let ci: bool = ci;
                let cpus: u32 = cpus;
                let mem: u64 = mem;
                let id = self.next_job_id();
                let job = Self::pool_job(
                    JobRequest {
                        id,
                        kind: JobKind::Container,
                        priority: None,
                        cpus: Some(cpus),
                        memory_mib: Some(mem * MIB_PER_GIB),
                        size: None,
                    },
                    ci,
                );
                self.engine.step(PlacementEvent::SubmitOwned {
                    job,
                    owner: Some(owner),
                })?;
            }
            submit_tla_step(owner) => {
                let owner: String = owner;
                let id = self.next_job_id();
                let job = Self::pool_job(
                    JobRequest {
                        id,
                        kind: JobKind::Tla,
                        priority: None,
                        cpus: None,
                        memory_mib: None,
                        size: Some(Size::Small),
                    },
                    false,
                );
                self.engine.step(PlacementEvent::SubmitOwned {
                    job,
                    owner: Some(owner),
                })?;
            }
            admit => {
                self.engine.step(PlacementEvent::Admit)?;
            }
            finish_step(id) => {
                let id: String = id;
                self.engine.step(PlacementEvent::Finish { id: JobId::new(id) })?;
            }
            cancel_step(id) => {
                let id: String = id;
                self.engine.step(PlacementEvent::Cancel { id: JobId::new(id) })?;
            }
            set_host_available_step(h, avail) => {
                let host: String = h;
                let available: bool = avail;
                self.engine.step(PlacementEvent::SetHostAvailable { host, available })?;
            }
            refresh_reservations => {
                self.engine.step(PlacementEvent::RefreshReservations {
                    now_ms: 120_000,
                    ready_since_ms: 0,
                })?;
            }
        })
    }
}

#[quint_run(
    spec = "../../models/placement/placement.qnt",
    main = "placement",
    max_samples = 15,
    max_steps = 15,
    seed = "0x1375"
)]
fn placement_matches_quint_spec() -> impl Driver {
    PlacementDriver::new()
}
