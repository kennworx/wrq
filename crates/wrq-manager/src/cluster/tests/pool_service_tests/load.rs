use wrq_core::UnixMillis;

struct LoadRunner {
    host: &'static str,
    load: [f64; 2],
}

impl crate::runner_transport::RunnerClient for LoadRunner {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        anyhow::ensure!(
            request.verb == "runner-cpu-load",
            "unexpected request {}",
            request.verb
        );
        Ok(crate::runner_transport::RunnerReply {
            host: Some(self.host.into()),
            cpu_loads: (0..4).map(|cpu| (cpu, self.load)).collect(),
            ..Default::default()
        })
    }
}

fn read_fake_loads(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    loads: [[f64; 2]; 2],
    now: u64,
) {
    let remotes = ["0", "1"]
        .into_iter()
        .zip(loads)
        .map(|(host, load)| {
            (
                host.to_owned(),
                std::sync::Arc::new(LoadRunner { host, load }) as _,
            )
        })
        .collect();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::refresh_cpu_load(
        coordinator,
        &remotes,
        &mut tasks,
        &mut crate::pool_service::LoadPoll::default(),
        UnixMillis::from_millis(now),
    );
    assert_eq!(tasks.len(), 2);
    for (id, task) in tasks {
        crate::pool_service::settle_task(coordinator, &id, task.join().unwrap(), now).unwrap();
    }
}

fn load_aware_pool(root: &std::path::Path) -> crate::Manager<crate::SqliteStore> {
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\n").unwrap();
    for host in pool.hosts.values_mut() {
        host.ledger.reload(config.clone());
    }
    crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        pool,
        120_000,
    )
    .unwrap()
}

#[test]
fn a_loaded_host_takes_nothing_while_an_idle_host_admits() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = load_aware_pool(root.path());
    for host in coordinator.state.pool.as_mut().unwrap().hosts.values_mut() {
        let mut config = host.ledger.config().clone();
        config.admit_by_load.hold_pressure_pct = 20;
        config.admit_by_load.resume_pressure_pct = 5;
        host.ledger.reload(config);
    }
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    // Both hosts have actual room, but their brakes prevent an otherwise fitting start.
    read_fake_loads(&mut coordinator, [[30.0, 10.0], [35.0, 10.0]], 1000);
    assert!(place_with_load(&mut coordinator, 1000).is_none());
    let holds = |coordinator: &crate::Manager<_>, host: &str| {
        coordinator.state.pool.as_ref().unwrap().hosts[host]
            .ledger
            .brake_totals()
            .1
    };
    assert_eq!(holds(&coordinator, "0"), 1);
    assert_eq!(holds(&coordinator, "1"), 1);
    assert!(place_with_load(&mut coordinator, 1000).is_none());
    assert_eq!(holds(&coordinator, "0"), 1);
    read_fake_loads(&mut coordinator, [[16.0, 10.0], [0.0, 0.0]], 2000);
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    assert_eq!(place_with_load(&mut coordinator, 2000).unwrap().host, "1");
    assert_eq!(holds(&coordinator, "0"), 2);
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running(),
        []
    );
}

fn place_with_load(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    now: u64,
) -> Option<wrq_core::PoolAdmission> {
    crate::admission_cpu::refresh_pool(coordinator, now);
    coordinator.state.pool.as_mut()?.admit_next(|_| true)
}

fn confirm_fake_start(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    placed: &wrq_core::PoolAdmission,
    runner_start: u64,
    now: u64,
) {
    let id = placed.admission.id.to_string();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.host = Some(placed.host.clone());
    job.phase = wrq_runner::Phase::Running;
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host.clone_from(&placed.host);
    attempt.phase = wrq_runner::Phase::Running;
    attempt.started_ms = runner_start;
    attempt.outcome = None;
    let reply = crate::runner_transport::RunnerReply {
        attempt: Some(attempt),
        ..Default::default()
    };
    crate::pool_service::settle_task(coordinator, &id, Ok(reply), now).unwrap();
}

#[test]
fn pushed_load_expires_without_a_new_sample_and_rejects_delayed_delivery() {
    use crate::runner_quic::load::{Inbox, Reading};
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    struct Push(Inbox);
    impl RunnerClient for Push {
        fn call(&self, _: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            anyhow::bail!("unexpected load RPC")
        }

        fn load_stream(&self) -> Option<Inbox> {
            Some(Arc::clone(&self.0))
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = load_aware_pool(root.path());
    let inbox = Inbox::default();
    let remotes = Runners::from([(
        "0".into(),
        Arc::new(Push(Arc::clone(&inbox))) as Arc<dyn RunnerClient>,
    )]);
    let mut tasks = crate::pool_service::Tasks::new();
    let mut last = crate::pool_service::LoadPoll::default();
    let mut refresh = |at, delay: Option<Duration>| {
        if let Some(delay) = delay {
            inbox.lock().unwrap().reading = Some(Reading {
                loads: (0..4).map(|cpu| (cpu, [20.0, 40.0])).collect(),
                age: Duration::from_secs(1),
                requested: Instant::now().checked_sub(delay).unwrap(),
            });
        }
        crate::pool_service::refresh_cpu_load(
            &mut coordinator,
            &remotes,
            &mut tasks,
            &mut last,
            UnixMillis::from_millis(at),
        );
        assert!(
            tasks.is_empty(),
            "a connected stream must not trigger polling"
        );
        crate::allocation_snapshot::capture(&coordinator.state, "0", at)[0]
            .host
            .pool_loads
            .as_ref()
            .and_then(|load| load.tests)
            .map(|load| load.avg10)
    };
    assert_eq!(refresh(10_000, Some(Duration::ZERO)), Some(20.0));
    assert_eq!(refresh(11_000, None), Some(20.0));
    assert_eq!(refresh(15_500, None), None);
    assert_eq!(refresh(17_000, Some(Duration::from_secs(5))), None);
    assert_eq!(refresh(18_000, Some(Duration::ZERO)), Some(20.0));
    assert!(inbox.lock().unwrap().quiet);
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("new-job").unwrap(),
        18_001,
    )
    .unwrap();
    crate::pool_service::refresh_cpu_load(
        &mut coordinator,
        &remotes,
        &mut tasks,
        &mut last,
        UnixMillis::from_millis(19_000),
    );
    assert!(!inbox.lock().unwrap().quiet);
}

#[test]
fn remote_pool_load_refreshes_while_inventory_is_delayed() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::sync::{mpsc, Arc, Mutex};

    struct DelayedInventory(Mutex<mpsc::Receiver<()>>);
    impl RunnerClient for DelayedInventory {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            match request.verb.as_str() {
                "runner-info" => {
                    self.0
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5))?;
                    anyhow::bail!("inventory failed");
                }
                "runner-cpu-load" => Ok(RunnerReply {
                    host: Some("0".into()),
                    cpu_loads: [(0, [20.0, 40.0])].into(),
                    ..Default::default()
                }),
                "runner-retain" => Ok(RunnerReply::default()),
                verb => panic!("unexpected request {verb}"),
            }
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let (release, wait) = mpsc::channel();
    let runner: Arc<dyn RunnerClient> = Arc::new(DelayedInventory(Mutex::new(wait)));
    let remotes = Runners::from([("0".into(), runner)]);
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    let started = crate::service::now();
    let mut last_load_poll = crate::pool_service::LoadPoll::default();
    let capture = |coordinator: &crate::Manager<crate::SqliteStore>, at| {
        crate::allocation_snapshot::capture(&coordinator.state, "0", at)[0]
            .host
            .pool_loads
            .as_ref()
            .and_then(|load| load.tests)
    };
    let want = Some(wrq_core::PoolLoad {
        avg10: 20.0,
        avg60: 40.0,
        max_cpu_avg10: 20.0,
    });
    for at in [started, started + 4_000] {
        crate::pool_service::refresh_cpu_load(
            &mut coordinator,
            &remotes,
            &mut tasks,
            &mut last_load_poll,
            UnixMillis::from_millis(at),
        );
        let sample = tasks
            .remove("%load:0")
            .expect("remote CPU load has a dedicated refresh")
            .join()
            .unwrap();
        crate::pool_service::settle_task(&mut coordinator, "%load:0", sample, at).unwrap();
        assert!(!tasks["@0"].is_finished());
        // An early stream deadline in a mixed pool cannot pull exec RPCs forward.
        last_load_poll.next = UnixMillis::from_millis(at + 350);
        for before_due in [at - 1, at + 350, at + 999] {
            crate::pool_service::refresh_cpu_load(
                &mut coordinator,
                &remotes,
                &mut tasks,
                &mut last_load_poll,
                UnixMillis::from_millis(before_due),
            );
            assert!(!tasks.contains_key("%load:0"));
        }
    }
    let across_gap = started + 5_500;
    assert_eq!(capture(&coordinator, across_gap), want);
    release.send(()).unwrap();
    let inventory = tasks.remove("@0").unwrap().join().unwrap();
    assert_eq!(
        inventory.as_ref().unwrap_err().to_string(),
        "inventory failed"
    );
    crate::pool_service::settle_task(&mut coordinator, "@0", inventory, across_gap).unwrap();
    assert_eq!(capture(&coordinator, across_gap), want);
    crate::pool_service::settle_task(
        &mut coordinator,
        "%load:0",
        Err(anyhow::anyhow!("load poll timed out")),
        across_gap,
    )
    .unwrap();
    assert_eq!(capture(&coordinator, across_gap), want);
    assert_eq!(capture(&coordinator, started + 10_000), None);
    tasks.remove("$0").unwrap().join().unwrap().unwrap();
}
