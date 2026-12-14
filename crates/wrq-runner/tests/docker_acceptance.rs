//! Walking-skeleton acceptance checks 1 and 3, on the fake Docker.
//! The real ledger drives real container attempts. TLA requests exercise its home-CPU rules
//! using short container fixtures; no model-checking engine is implemented by these tests.
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    time::{Duration, Instant},
};
use wrq_core::{
    Admission, ContainerJob, HostConfig, JobFile, JobId, JobKind, JobRequest, Ledger, Size,
};
use wrq_runner::{
    ContainerEngine as _, MockEngineGuard, Outcome, Phase, RunRequest, Runner, RunnerConfig,
};

#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/wait.rs"]
mod wait;

struct Fixture {
    dir: scratch::Scratch,
    ledger: Ledger,
    runner: Runner,
    jobs: BTreeMap<String, ContainerJob>,
    /// Last, so it is dropped after everything that may still call it.
    engine: MockEngineGuard,
}

impl Fixture {
    fn new() -> Self {
        let engine = wrq_runner::MockEngine::install();
        let info = engine.daemon_info(Duration::from_secs(1)).unwrap();
        assert!(
            info.get("NCPU").unwrap().as_u64().unwrap() >= 3,
            "acceptance requires at least 3 local Docker CPUs"
        );
        let dir = scratch::Scratch::new();
        fs::create_dir(dir.path().join("tree")).unwrap();
        fs::write(dir.path().join("tree/compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'until test -e release; do sleep 0.05; done']\n    volumes: [scratch:/scratch]\n  sidecar:\n    image: alpine:3.20\n    command: [sh, -c, 'while :; do sleep 1; done']\nvolumes:\n  scratch: {}\n").unwrap();
        let compose = fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap();
        fs::write(
            dir.path().join("tree/sidecars.yml"),
            compose.replace("  job:\n", "  job:\n    depends_on: [sidecar]\n"),
        )
        .unwrap();
        let config = HostConfig::parse("[cpus]\ntla=[2]\ngeneral=[0,1]\n[memory]\ntotal='256MiB'\nreserve='64MiB'\n[sizes.small]\ncpus=1\nmemory='32MiB'\n[sizes.medium]\ncpus=2\nmemory='64MiB'\n[sizes.big]\ncpus=1\nmemory='32MiB'\nmay_borrow=false\n").unwrap();
        let runner = Runner::new(
            dir.path().join("attempts"),
            RunnerConfig {
                host: format!(
                    "accept-{}",
                    dir.path().file_name().unwrap().to_string_lossy()
                ),
                stop_grace: Duration::from_secs(1),
                ..RunnerConfig::default()
            },
        )
        .unwrap();
        Self {
            dir,
            ledger: Ledger::new(config),
            runner,
            jobs: BTreeMap::new(),
            engine,
        }
    }

    fn queue(&mut self, id: &str, cpus: u32, memory: u64, priority: i32, sidecar: bool) {
        let extra = if sidecar {
            "[jobs.test.sidecars.sidecar]\ncpus=1\nmemory='32MiB'\n"
        } else {
            ""
        };
        let compose = if sidecar {
            "sidecars.yml"
        } else {
            "compose.yml"
        };
        let text = format!("[jobs.test]\nkind='container'\ncompose='{compose}'\nservice='job'\ncpus={cpus}\nmemory='{memory}MiB'\ntimeout='300s'\n{extra}");
        let job = JobFile::parse(&text).unwrap().job("test").unwrap().clone();
        self.ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: Some(priority),
                cpus: Some(cpus),
                memory_mib: Some(memory),
                size: None,
            })
            .unwrap();
        self.jobs.insert(id.into(), job);
    }

    fn queue_tla(&mut self, id: &str, size: Size) {
        let spec = self.ledger.config().size(size).clone();
        self.queue(id, spec.cpus, spec.memory_mib, 50, false);
        assert!(self.ledger.withdraw(&JobId::new(id)));
        self.ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Tla,
                priority: None,
                cpus: None,
                memory_mib: None,
                size: Some(size),
            })
            .unwrap();
    }

    fn admit(&mut self, id: &str) -> Admission {
        let admission = self.ledger.admit_next().expect("expected an admission");
        assert_eq!(admission.id.to_string(), id);
        let attempt = self
            .runner
            .start(RunRequest {
                id,
                tree: &self.dir.path().join("tree"),
                job: self.jobs.get(id).expect("queued fixture job"),
                cpu_ids: &admission.cpus,
                args: &[],
                project: "acceptance",
                worktree: "/acceptance",
                owner: None,
                tests_pool: admission.tests_pool.as_ref(),
            })
            .unwrap();
        assert_eq!(attempt.phase, Phase::Running, "{attempt:?}");
        self.inspect();
        admission
    }

    fn inspect(&self) {
        let mut held = BTreeSet::new();
        let mut pooled = 0;
        let mut total_memory = 0;
        for admission in self.ledger.running() {
            let id = admission.id.to_string();
            let job = self.jobs.get(&id).expect("admitted fixture job");
            let resources = self.runner.resources(&id).unwrap();
            assert_eq!(resources.len(), 1 + job.sidecars.len());
            let ids = admission
                .tests_pool
                .as_ref()
                .map_or(admission.cpus.as_slice(), |pool| &pool.ids);
            for resource in resources {
                let bytes = self
                    .engine
                    .inspect_container(&resource, Duration::from_secs(1))
                    .unwrap()
                    .unwrap();
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let value = &value;
                assert_eq!(value.pointer("/State/Running").unwrap(), true);
                let service = value
                    .pointer("/Config/Labels/com.docker.compose.service")
                    .unwrap()
                    .as_str()
                    .unwrap();
                // The quota is shared: every service is pinned to all of the job's CPUs, and a
                // sidecar's declared cap only lowers its own CPU and memory limits.
                let (cpus, limit) = if service == job.service {
                    (job.resources.cpus, job.resources.memory.bytes())
                } else {
                    let cap = job.sidecars.get(service).expect("declared sidecar");
                    (
                        cap.cpus.expect("capped sidecar"),
                        cap.memory.expect("capped sidecar").bytes(),
                    )
                };
                let actual_ids: Vec<u32> = value
                    .pointer("/HostConfig/CpusetCpus")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .split(',')
                    .flat_map(|part| {
                        let (first, last) = part.split_once('-').unwrap_or((part, part));
                        first.parse::<u32>().unwrap()..=last.parse::<u32>().unwrap()
                    })
                    .collect();
                assert_eq!(actual_ids, ids, "{service} uses the admitted cpuset");
                assert_eq!(
                    value.pointer("/HostConfig/NanoCpus").unwrap(),
                    u64::from(cpus) * 1_000_000_000
                );
                assert_eq!(value.pointer("/HostConfig/Memory").unwrap(), limit);
                assert!(limit <= admission.memory_mib * 1024 * 1024);
            }
            assert!(
                ids.iter().all(|cpu| [0, 1, 2].contains(cpu)),
                "reserve CPU used"
            );
            if let Some(share) = &admission.tests_pool {
                pooled += share.cpus;
            } else {
                for cpu in ids {
                    assert!(held.insert(*cpu), "jobs share exclusive CPU {cpu}");
                }
            }
            total_memory += admission.memory_mib;
        }
        assert!(pooled <= 2, "general pool capacity exceeded");
        assert!(held.len() <= 3);
        assert!(total_memory <= self.ledger.config().usable_memory_mib());
    }

    fn finish(&mut self, id: &str) {
        for resource in self.runner.resources(id).unwrap() {
            let bytes = self
                .engine
                .inspect_container(&resource, Duration::from_secs(1))
                .unwrap()
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            if value
                .pointer("/Config/Labels/com.docker.compose.service")
                .unwrap()
                == "job"
            {
                let dir = self.engine.container_dir(&resource).unwrap();
                fs::write(dir.join("release"), b"").unwrap();
            }
        }
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let attempt =
                wait::patiently(&format!("a docker stats reply while polling {id}"), || {
                    wait::busy_host(self.runner.poll(id))
                });
            if attempt.phase == Phase::Ended {
                assert_eq!(attempt.outcome, Some(Outcome::Passed), "{attempt:?}");
                break;
            }
            assert!(Instant::now() < deadline, "job {id} did not end");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
        }
        let host = self.runner.config().host.as_str();
        for item in self
            .engine
            .list_containers(true, Duration::from_secs(1))
            .unwrap()
        {
            assert!(
                !(item
                    .pointer("/Config/Labels/wrq.host")
                    .and_then(serde_json::Value::as_str)
                    == Some(host)
                    && item
                        .pointer("/Config/Labels/wrq.job")
                        .and_then(serde_json::Value::as_str)
                        == Some(id)),
                "leftover container for {id}"
            );
        }
        for item in self.engine.list_volumes(Duration::from_secs(1)).unwrap() {
            assert!(
                !(item
                    .pointer("/Labels/wrq.host")
                    .and_then(serde_json::Value::as_str)
                    == Some(host)
                    && item
                        .pointer("/Labels/wrq.job")
                        .and_then(serde_json::Value::as_str)
                        == Some(id)),
                "leftover volume for {id}"
            );
        }
        assert!(self.ledger.finish(&JobId::new(id)));
    }
}

#[test]
fn docker_acceptance_1_pinning_sidecars_and_memory_limits() {
    let mut f = Fixture::new();
    f.queue("sidecars", 2, 96, 100, true);
    f.queue("waiting", 1, 128, 100, false);
    assert_eq!(f.admit("sidecars").tests_pool.unwrap().ids, [0, 1]);
    assert!(
        f.ledger.admit_next().is_none(),
        "general CPU capacity exceeded"
    );
    f.finish("sidecars");
    assert_eq!(f.admit("waiting").tests_pool.unwrap().ids, [0, 1]);
    f.finish("waiting");
}

// Two jobs at each priority prove FIFO without extra container attempts.
#[test]
fn docker_acceptance_3_queue_priority_and_fifo() {
    let mut f = Fixture::new();
    // Hold every CPU while many short jobs queue. One admission at a time makes order observable.
    f.queue("holder", 2, 32, 100, false);
    f.admit("holder");
    for i in 0..6 {
        f.queue(&format!("short-{i}"), 2, 32, i % 3, false);
    }
    assert!(f.ledger.admit_next().is_none());
    f.finish("holder");
    for priority in (0..3).rev() {
        for i in (0..6).filter(|i| i % 3 == priority) {
            let id = format!("short-{i}");
            f.admit(&id);
            assert!(f.ledger.admit_next().is_none());
            f.finish(&id);
        }
    }
}

#[test]
fn docker_acceptance_3_skip_lending_and_memory() {
    let mut f = Fixture::new();
    // Smaller skips blocked bigger; equal CPU demands do not skip a memory-blocked job.
    f.queue("held", 1, 128, 100, false);
    f.admit("held");
    f.queue("big", 2, 64, 100, false);
    f.queue("small", 1, 32, 100, false);
    f.admit("small");
    assert!(f.ledger.admit_next().is_none());
    f.finish("small");
    f.finish("held");
    f.admit("big");
    f.finish("big");
    f.queue("memory-held", 1, 160, 100, false);
    f.admit("memory-held");
    f.queue("memory-blocked", 1, 64, 100, false);
    f.queue("equal", 1, 32, 100, false);
    f.queue("bigger", 2, 32, 100, false);
    assert!(
        f.ledger.admit_next().is_none(),
        "equal or bigger skipped smaller on memory"
    );
    f.finish("memory-held");
    f.admit("memory-blocked");
    f.admit("equal");
    assert!(f.ledger.admit_next().is_none());
    f.finish("memory-blocked");
    assert!(f.ledger.admit_next().is_none());
    f.finish("equal");
    f.admit("bigger");
    f.finish("bigger");
}

#[test]
fn docker_acceptance_3_lending_obeys_cpu_sets() {
    let mut f = Fixture::new();
    let mut config = f.ledger.config().clone();
    config.may_borrow_tla = true;
    config.borrow_tla_max_cpus = 1;
    f.ledger.reload(config);

    f.queue("general", 2, 32, 100, false);
    assert_eq!(f.admit("general").tests_pool.unwrap().ids, [0, 1]);
    f.queue("borrower", 1, 32, 100, false);
    let borrower = f.admit("borrower");
    assert_eq!(borrower.borrowed, [2]);
    assert!(borrower.tests_pool.is_none());

    f.queue_tla("model", Size::Small);
    f.queue("next", 1, 32, 100, false);
    assert!(f.ledger.admit_next().is_none());
    f.finish("borrower");
    let model = f.admit("model");
    assert_eq!(model.cpus, [2]);
    assert!(model.borrowed.is_empty());

    f.finish("general");
    assert_eq!(f.admit("next").tests_pool.unwrap().ids, [0, 1]);
    f.finish("next");
    f.finish("model");
    assert!(f.ledger.running().is_empty());
    assert!(f.ledger.waiting_ids().is_empty());
}
