#[test]
fn pool_tick_cancels_expired_foreground_jobs_before_admission() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        1,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(
        &mut coordinator,
        &std::collections::BTreeMap::new(),
        &mut tasks,
        1,
    )
    .unwrap();
    assert!(
        tasks.is_empty(),
        "an expired lease must never start a runner operation"
    );
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert_eq!(coordinator.state.waiting_ids(), []);
    assert_eq!(
        coordinator.store.load().unwrap().unwrap().jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
}

#[test]
fn pool_image_probe_waits_for_a_committed_host_pin() {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use crate::Store;
    use std::{
        collections::BTreeMap,
        sync::{mpsc, Arc},
        time::Duration,
    };

    struct Probe(mpsc::Sender<String>, std::sync::Mutex<mpsc::Receiver<()>>);
    impl RunnerClient for Probe {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            self.0.send(request.verb.clone()).unwrap();
            self.1
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))?;
            Ok(RunnerReply::default())
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&path).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"; 9]),
        120_000,
    )
    .unwrap();
    let now = 610_001;
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    ledger.reload(wrq_core::HostConfig::parse(
        "lend_tla_as_pool=true\n[cpus]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true",
    ).unwrap());
    // Tests has only 5.6 CPUs of room; the aged 8-CPU head fits the quiet lent pool.
    ledger.observe_cpu_loads(
        (0..28)
            .map(|cpu| (cpu, [if cpu < 16 { 50.0 } else { 0.0 }; 2]))
            .collect(),
        now,
    );
    let mut request = crate::Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.job_file = submission.job_file.replace("cpus=1", "cpus=8");
    submission.lease = None;
    submission.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    let id = wrq_core::JobId::new(&submission.id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_pin BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'pin save refused'); END;").unwrap();
    let (send, receive) = mpsc::channel();
    let (release, pending) = mpsc::channel();
    let remotes: Runners =
        BTreeMap::from([("0".into(), Arc::new(Probe(send, pending.into())) as _)]);
    let mut tasks = BTreeMap::new();
    let error = crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now).unwrap_err();
    assert!(format!("{error:#}").contains("pin save refused"));
    assert_eq!(
        receive.recv_timeout(Duration::from_millis(500)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    assert_eq!(
        coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .pool
            .unwrap()
            .pinned_host(&id),
        None
    );
    db.execute_batch("DROP TRIGGER refuse_pin").unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now + 1).unwrap();
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(2)).unwrap(),
        "runner-image-check"
    );
    let persisted = coordinator.store.load().unwrap().unwrap();
    assert_eq!(persisted.pool.unwrap().pinned_host(&id), Some("0"));
    assert_eq!(persisted.jobs["job-1"].host.as_deref(), Some("0"));
    assert_eq!(persisted.jobs["job-1"].phase, wrq_runner::Phase::Queued);
    assert!(persisted.jobs["job-1"].admitted.is_none());
    let saved = coordinator.saved_ms;
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now + 2).unwrap();
    let state = &mut coordinator.state;
    let input = state.host_view_input();
    let expected = "waiting for first image check";
    assert_eq!(
        crate::http_views::host(&input, "0")["waiting"][0]["why"],
        expected
    );
    assert_ne!(
        crate::http_views::host(&input, "1")["waiting"][0]["why"],
        expected
    );
    let view = crate::jobs::ListViewCache::default().publish(state, "0");
    let waits = &view.waiting["job-1"];
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].host, "0");
    assert_eq!(waits[0].full, expected);
    let list = crate::manager::snapshot_ls(&view, &crate::Request::new("ls")).unwrap();
    assert!(!list.jobs[0].waiting_truncated);
    assert!(view.head_waiting.as_deref().unwrap().contains(expected));
    let (_, detail) = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "0")
        .unwrap()
        .parity_detail_at(state, &view, "job-1", now + 2)
        .unwrap();
    assert_eq!(detail["host"], "0");
    assert_eq!(detail["waiting_for"], "waiting for first image check on 0");
    assert_eq!(
        coordinator.saved_ms, saved,
        "the in-flight probe is not another urgent save"
    );
    release.send(()).unwrap();
}

#[test]
fn pool_follow_up_probe_delivers_success_after_a_docker_timeout() {
    pool_follow_up_after_docker_timeout(false, false);
}

#[test]
fn pool_follow_up_probe_delivers_the_second_named_docker_timeout() {
    pool_follow_up_after_docker_timeout(true, false);
}

#[test]
fn pool_follow_up_probe_delivers_project_claim_after_a_create_timeout() {
    pool_follow_up_after_docker_timeout(false, true);
}

#[test]
fn pool_follow_up_probe_delivers_the_second_named_project_create_timeout() {
    pool_follow_up_after_docker_timeout(true, true);
}

fn pool_follow_up_after_docker_timeout(twice: bool, claim: bool) {
    use crate::{
        image_admission::Check,
        runner_transport::{Remote, RunnerFault, RunnerReply, RunnerRequest, Runners},
    };
    use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let bin = root.path().join("shim-bin");
    fs::create_dir_all(&bin).unwrap();
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![bin.clone()];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let id = "job-1";
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission(id).unwrap(),
        0,
    )
    .unwrap();
    let mut images = wrq_runner::PreparedImages {
        project: "wrq-job".into(),
        ..Default::default()
    };
    let name = if claim {
        images.keys.insert("job".into(), "a".repeat(64));
        "docker volume create wrq-job: still running after 600s"
    } else {
        "docker image inspect: still running after 10s"
    };
    let reply = RunnerReply {
        host: Some("0".into()),
        version: wrq_core::PROTOCOL_VERSION,
        image_check: (!twice).then(|| Check::Ready(images.clone())),
        error: twice.then(|| name.into()),
        ..Default::default()
    };
    let reply_path = root.path().join("reply");
    let request_path = root.path().join("request");
    fs::write(&reply_path, serde_json::to_vec(&reply).unwrap()).unwrap();
    // Model the exec deadline without waiting for real Docker bounds. The project claim
    // follows image readiness; even a successful retry can reply well after the first 600 s.
    let duration = match (claim, twice) {
        (false, false) => 11,
        (false, true) => 21,
        (true, false) => 650,
        (true, true) => 1_250,
    };
    for (program, script) in [
        (
            "timeout",
            format!("#!/bin/sh\n[ \"$1\" -ge {duration} ] || exit 124\nshift\nexec \"$@\"\n"),
        ),
        (
            "docker",
            format!(
                "#!/bin/sh\ncat > '{}'\ncat '{}'\n",
                request_path.display(),
                reply_path.display()
            ),
        ),
    ] {
        let path = bin.join(program);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let remotes: Runners = [(
        "0".into(),
        Arc::new(Remote {
            context: "fake".into(),
            container: "runner".into(),
        }) as _,
    )]
    .into();
    for reservation in [None, Some("reservation".into())] {
        let result = crate::pool_service::image_probe(
            &remotes,
            Some("0"),
            &coordinator.state.jobs[id],
            Some(images.clone()),
            Default::default(),
            reservation,
        )
        .join()
        .unwrap();
        if twice {
            let error = result.unwrap_err().downcast::<RunnerFault>().unwrap();
            assert_eq!(error.message, name);
        } else {
            assert!(
                matches!(result.unwrap().0, Check::Ready(ready) if ready.project == images.project)
            );
        }
        let request: RunnerRequest =
            serde_json::from_slice(&fs::read(&request_path).unwrap()).unwrap();
        assert!(request.images.is_some() && request.archive.is_none());
    }
}
