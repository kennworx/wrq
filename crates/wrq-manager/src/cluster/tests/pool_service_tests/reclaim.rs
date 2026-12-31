struct ReclaimRunner {
    host: &'static str,
    calls: std::sync::atomic::AtomicUsize,
    confirm: std::sync::atomic::AtomicBool,
    unfreezes: std::sync::atomic::AtomicUsize,
    confirmed: std::sync::atomic::AtomicBool,
}

impl crate::runner_transport::RunnerClient for ReclaimRunner {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        use std::sync::atomic::Ordering::SeqCst;
        if request.verb == "runner-unfreeze" {
            assert!(self.confirmed.load(SeqCst));
            self.unfreezes.fetch_add(1, SeqCst);
            anyhow::bail!("fake unfreeze observation omitted");
        }
        if request.verb != crate::runner_transport::MOVE_CPUSET {
            anyhow::bail!("no observation from fake");
        }
        assert_eq!(request.expected_host.as_deref(), Some(self.host));
        assert_eq!(request.id, format!("borrower-{}", self.host));
        let placement = request.placement_move.as_ref().unwrap();
        assert_eq!(placement.instance, format!("runner-{}", self.host));
        assert_eq!(placement.cpus, [0]);
        self.calls.fetch_add(1, SeqCst);
        anyhow::ensure!(self.confirm.load(SeqCst), "lost reclaim reply");
        self.confirmed.store(true, SeqCst);
        Ok(crate::runner_transport::RunnerReply {
            host: Some(self.host.into()),
            ..Default::default()
        })
    }
}

// r[verify sched.lend-reclaim]
#[test]
fn pool_reclaim_waits_for_the_selected_hosts_reply() {
    pool_reclaim_waits(false, false);
}

// r[verify sched.lend-reclaim]
#[test]
fn pool_reclaim_before_thaw_waits_for_the_owning_hosts_reply() {
    pool_reclaim_waits(true, false);
}

#[test]
fn pool_reclaim_does_not_pin_fresh_model_after_host_loss() {
    pool_reclaim_waits(false, true);
}

fn pool_reclaim_waits(thaw: bool, failover: bool) {
    use std::{
        sync::{atomic::Ordering::SeqCst, Arc},
        time::{Duration, Instant},
    };
    use wrq_core::{HostConfig, JobId};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    for host in pool.hosts.values_mut() {
        host.ledger.reload(config.clone());
    }
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let model = crate::manager_tests::tla_submission();
    let id = model.id.clone();
    let model_id = JobId::new(&id);
    if thaw {
        crate::fixtures::submit(&mut coordinator, model.clone(), 1).unwrap();
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_next(|_| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
        coordinator.state.freeze(&model_id, true);
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .hosts
            .get_mut("0")
            .unwrap()
            .ledger
            .observe_manual_freeze(&model_id, true);
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.frozen = true;
        job.attempt.as_mut().unwrap().frozen = true;
    }
    let mut remotes = crate::runner_transport::Runners::new();
    let mut fakes = Vec::new();
    for host in ["0", "1"] {
        for id in [format!("fill-{host}"), format!("borrower-{host}")] {
            crate::fixtures::submit(
                &mut coordinator,
                crate::fixtures::container_submission(&id).unwrap(),
                1,
            )
            .unwrap();
            let pool = coordinator.state.pool.as_mut().unwrap();
            let placed = pool
                .admit_selected_on(|_, h| h == host, |_, _| true)
                .unwrap();
            assert_eq!(
                placed.admission.tests_pool.as_ref().unwrap().lent,
                id.starts_with("borrower-")
            );
            coordinator
                .state
                .jobs
                .get_mut(&id)
                .unwrap()
                .record_admission(&placed.admission, None, None);
            confirm_fake_start(&mut coordinator, &placed, 1, 1);
        }
        coordinator.coverage.insert(
            host.into(),
            wrq_runner::Coverage {
                instance: format!("runner-{host}"),
                number: 2,
            },
        );
        coordinator.model_runners.insert(host.into(), (None, false));
        let fake = Arc::new(ReclaimRunner {
            host,
            calls: Default::default(),
            confirm: Default::default(),
            unfreezes: Default::default(),
            confirmed: Default::default(),
        });
        remotes.insert(host.into(), fake.clone());
        fakes.push(fake);
    }
    if thaw {
        assert!(coordinator.state.freeze(&model_id, false));
    } else {
        crate::fixtures::submit(&mut coordinator, model, 2).unwrap();
    }
    let mut tasks = crate::pool_service::Tasks::new();
    if !thaw && !failover {
        let borrower = coordinator
            .state
            .jobs
            .get_mut("borrower-0")
            .unwrap()
            .attempt
            .take();
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 3).unwrap();
        let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
        assert!(ledger.starts_on_lent_cpus(&JobId::new("borrower-0")));
        assert_eq!(fakes[0].calls.load(SeqCst), 0);
        coordinator
            .state
            .jobs
            .get_mut("borrower-0")
            .unwrap()
            .attempt = borrower;
    }
    let failed_before = coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .failed_reclaims();
    let start = Instant::now();
    let mut tick_until = |coordinator: &mut crate::Manager<_>,
                          now,
                          age,
                          ready: &dyn Fn(&crate::Manager<_>) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let pool = coordinator.state.pool.as_mut().unwrap();
            for host in ["0", "1"] {
                if pool.hosts[host].available {
                    pool.contact(host, wrq_core::HostEvent::Answered, now);
                }
            }
            crate::pool_service::tick_at(
                coordinator,
                &remotes,
                &mut tasks,
                wrq_core::UnixMillis::from_millis(now),
                start + Duration::from_secs(age),
            )
            .unwrap();
            if ready(coordinator) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected selected-host reclaim to progress"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
        }
    };
    tick_until(&mut coordinator, 3, 0, &|c| {
        c.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .failed_reclaims()
            > failed_before
    });
    let job = &coordinator.state.jobs[&id];
    if thaw {
        assert!(job.frozen);
    } else {
        assert_eq!(job.phase, wrq_runner::Phase::Queued);
    }
    let progress = coordinator
        .progress_of(job, std::slice::from_ref(&model_id))
        .unwrap();
    let note = progress.waiting_for.as_deref().unwrap();
    assert!(progress.line(job, 3).contains(note));
    assert!(progress.describe().unwrap().contains(note));
    assert!(!note.contains("deadline"));
    assert!(
        note.contains("host 0") && note.contains("8,9") && note.contains("lost reclaim reply"),
        "{note}"
    );
    if thaw {
        assert!(coordinator.state.freeze(&model_id, true));
        assert!(coordinator
            .progress_of(&coordinator.state.jobs[&id], &[])
            .unwrap()
            .waiting_for
            .is_none());
        assert!(coordinator.state.freeze(&model_id, false));
    }
    // A wall-clock jump past the deadline does not age the reclaim clock.
    tick_until(&mut coordinator, 120_003, 0, &|c| {
        let progress = c
            .progress_of(&c.state.jobs[&id], std::slice::from_ref(&model_id))
            .unwrap();
        assert!(!progress
            .waiting_for
            .as_deref()
            .unwrap()
            .contains("deadline"));
        true
    });
    tick_until(&mut coordinator, 120_004, 60, &|c| {
        let job = &c.state.jobs[&id];
        assert!(if thaw {
            job.frozen
        } else {
            job.phase == wrq_runner::Phase::Queued
        });
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"].ledger.reclaims(),
            0
        );
        c.progress_of(job, std::slice::from_ref(&model_id))
            .unwrap()
            .waiting_for
            .is_some_and(|note| note.contains("reclaim deadline") && note.contains("borrower-0"))
    });
    if failover {
        let pool = coordinator.state.pool.as_mut().unwrap();
        assert!(pool.pinned_host(&model_id).is_none());
        pool.hosts.get_mut("0").unwrap().available = false;
        pool.hosts
            .get_mut("1")
            .unwrap()
            .ledger
            .finish(&JobId::new("borrower-1"));
    } else {
        fakes[0].confirm.store(true, SeqCst);
    }
    tick_until(&mut coordinator, 120_005, 61, &|c| {
        let job = &c.state.jobs[&id];
        job.phase == wrq_runner::Phase::Running
            && !job.frozen
            && (!thaw || fakes[0].unfreezes.load(SeqCst) > 0)
    });
    if failover {
        assert_eq!(coordinator.state.jobs[&id].host.as_deref(), Some("1"));
        assert_eq!(fakes[1].calls.load(SeqCst), 0);
        return;
    }
    assert_eq!(coordinator.state.jobs[&id].host.as_deref(), Some("0"));
    let ledger = &coordinator.state.pool.as_ref().unwrap().hosts["0"].ledger;
    assert_eq!(
        ledger
            .running()
            .iter()
            .find(|a| a.id == model_id)
            .unwrap()
            .cpus,
        [8, 9]
    );
    assert!(fakes[0].calls.load(SeqCst) >= 2);
    assert_eq!(fakes[1].calls.load(SeqCst), 0);
    assert!(
        coordinator.state.pool.as_ref().unwrap().hosts["1"]
            .ledger
            .running()[1]
            .tests_pool
            .as_ref()
            .unwrap()
            .lent
    );
}
