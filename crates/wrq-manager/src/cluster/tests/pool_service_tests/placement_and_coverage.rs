// r[verify jobs.admission-record]
#[test]
fn docker_pool_tick_commits_tla_host_and_resources_before_contacting_runner() {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    let missing = crate::runner_transport::Remote {
        context: "default".into(),
        container: format!(
            "wrq-missing-placement-{}",
            root.path().file_name().unwrap().to_string_lossy()
        ),
    };
    let remotes =
        std::collections::BTreeMap::from([("0".into(), std::sync::Arc::new(missing) as _)]);
    coordinator.model_runners.insert("0".into(), (None, false));
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(saved.jobs[&id].host.as_deref(), Some("0"));
    assert_eq!(saved.jobs[&id].phase, wrq_runner::Phase::Running);
    assert_eq!(saved.jobs[&id].cpu_ids, [0]);
    assert_eq!(
        saved.pool.as_ref().unwrap().hosts["0"].ledger.running()[0].memory_mib,
        1024
    );
    // The job keeps what it was admitted with, saved with the admission.
    assert_eq!(
        saved.jobs[&id].admitted,
        Some(crate::Admitted {
            cpu_rounded_from: None,
            cpu_rounding: None,
            cpus: 1,
            pool_size: None,
            pool_lent: false,
            memory_mib: 1024,
            cap_secs: Some(300),
            disk_cap_mib: None
        })
    );
    let result = tasks.remove(&id).unwrap().join().unwrap();
    assert!(result.unwrap_err().to_string().contains("runner transport"));
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .len(),
        1,
        "transport failure cannot release a committed reservation"
    );
}

#[test]
fn pool_volume_identity_distinguishes_sources_and_keys() {
    let source = crate::Source {
        project: "a/b".into(),
        worktree: "c".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
    };
    let other = crate::Source {
        project: "a".into(),
        worktree: "b/c".into(),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
    };
    assert_ne!(
        crate::pool_config::volume_id(&source, "cache"),
        crate::pool_config::volume_id(&other, "cache")
    );
}

// r[verify jobs.cleanup-hold]
#[test]
fn pool_keeps_reservations_until_runner_cleanup_finishes() {
    for outcome in [
        wrq_runner::Outcome::Passed,
        wrq_runner::Outcome::Paused("at cap".into()),
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap();
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::submission());
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_next(|_| true)
            .unwrap();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.host = Some("0".into());
        job.phase = wrq_runner::Phase::Running;
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.outcome = Some(outcome.clone());
        coordinator
            .observed("job-1", Ok(attempt.clone()), false)
            .unwrap();
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            1
        );
        assert_eq!(
            coordinator.state.jobs["job-1"].phase,
            wrq_runner::Phase::Running
        );
        attempt.cleaned = true;
        attempt.written_bytes = Some(123);
        let reply = crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            ..Default::default()
        };
        let wire = serde_json::to_vec(&reply).unwrap();
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&wire).unwrap();
        coordinator
            .observed("job-1", Ok(reply.attempt.unwrap()), false)
            .unwrap();
        assert_eq!(coordinator.state.jobs["job-1"].written_bytes, Some(123));
        assert_eq!(
            coordinator.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running(),
            []
        );
        assert_eq!(coordinator.state.jobs["job-1"].outcome, Some(outcome));
    }
}

/// A runner that records the coverage of each snapshot it receives and answers with one of its own.
struct Retaining(std::sync::Mutex<Vec<Option<wrq_runner::Coverage>>>);

impl crate::runner_transport::RunnerClient for Retaining {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        if request.verb == "runner-retain" {
            self.0
                .lock()
                .map_err(|_poison| anyhow::anyhow!("coverage lock poisoned"))?
                .push(request.coverage.clone());
        }
        Ok(crate::runner_transport::RunnerReply::default())
    }
}

#[tokio::test(start_paused = true)]
async fn idle_retention_reconciles_on_deadline_change_failure_and_replacement() {
    use crate::pool_service::{refresh, settle_task, Tasks};
    use crate::runner_transport::{RunnerReply, Runners};
    use std::{sync::Arc, time::Duration};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let remotes = Runners::from([(
        "0".to_owned(),
        Arc::new(Retaining(std::sync::Mutex::default())) as _,
    )]);
    let info = |id: &str| RunnerReply {
        host: Some("0".into()),
        instance: Some(id.into()),
        ..Default::default()
    };
    settle_task(&mut coordinator, "@0", Ok(info("first")), 1).unwrap();
    let coverage = wrq_runner::Coverage {
        instance: "first".into(),
        number: 7,
    };
    let sent = |c: &mut crate::Manager<_>, fail| {
        let mut tasks = Tasks::new();
        refresh(c, &remotes, &mut tasks).unwrap();
        tasks.remove("@0").unwrap().join().unwrap().unwrap();
        let Some(task) = tasks.remove("$0") else {
            return false;
        };
        let mut reply = task.join().unwrap().unwrap();
        reply.coverage = Some(coverage.clone());
        let result = if fail {
            Err(anyhow::anyhow!("lost reply"))
        } else {
            Ok(reply)
        };
        settle_task(c, "$0", result, 2).unwrap();
        true
    };
    assert!(sent(&mut coordinator, false));
    assert!(sent(&mut coordinator, false), "echo new coverage");
    tokio::time::advance(Duration::from_secs(59)).await;
    assert!(!sent(&mut coordinator, false));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(sent(&mut coordinator, true), "reconcile remote changes");
    assert!(sent(&mut coordinator, false), "retry failed delivery");
    assert!(!sent(&mut coordinator, false));
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&submit, 3).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("0".into());
    assert!(
        sent(&mut coordinator, false),
        "checkpoint protection changed"
    );
    assert!(!sent(&mut coordinator, false));
    settle_task(&mut coordinator, "@0", Ok(info("replacement")), 4).unwrap();
    assert!(sent(&mut coordinator, false), "new runner needs a snapshot");
}

// r[verify jobs.orphan-coverage]
#[test]
fn a_snapshot_carries_the_last_retain_reply_of_its_host_and_none_before_it() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let runner = std::sync::Arc::new(Retaining(std::sync::Mutex::default()));
    let remotes: crate::runner_transport::Runners = [("0".to_owned(), runner.clone() as _)].into();
    let snapshot = |coordinator: &mut crate::Manager<_>| {
        let mut tasks = crate::pool_service::Tasks::new();
        crate::pool_service::refresh(coordinator, &remotes, &mut tasks).unwrap();
        tasks.remove("$0").unwrap().join().unwrap().unwrap()
    };
    snapshot(&mut coordinator);
    let coverage = wrq_runner::Coverage {
        instance: "0123456789abcdef".into(),
        number: 7,
    };
    let reply = crate::runner_transport::RunnerReply {
        coverage: Some(coverage.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "$0", Ok(reply), 1).unwrap();
    snapshot(&mut coordinator);
    // A reply from a runner that names none (an older one) withdraws the coverage again.
    let silent = crate::runner_transport::RunnerReply::default();
    crate::pool_service::settle_task(&mut coordinator, "$0", Ok(silent), 2).unwrap();
    snapshot(&mut coordinator);
    assert_eq!(*runner.0.lock().unwrap(), [None, Some(coverage), None]);
}
