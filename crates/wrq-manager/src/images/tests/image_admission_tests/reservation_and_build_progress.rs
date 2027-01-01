#[test]
fn aging_reservation_waits_for_image_readiness() {
    use wrq_core::{JobId, JobKind, JobRequest, MemoryAging};

    let dir = tempfile::tempdir().unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let ledger = &mut pool.hosts.get_mut("0").unwrap().ledger;
    let mut config = ledger.config().clone();
    config.admission = Some(MemoryAging {
        reserve_after: std::time::Duration::from_millis(1),
        reserve_max: std::time::Duration::from_millis(100),
    });
    ledger.reload(config);
    ledger
        .submit(JobRequest {
            id: JobId::new("running"),
            kind: JobKind::Tla,
            size: Some(wrq_core::Size::Small),
            memory_mib: Some(62 * 1024),
            cpus: None,
            priority: None,
        })
        .unwrap();
    ledger.admit_next().unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    submission.job_file = submission.job_file.replace("128MiB", "2GiB");
    submission.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    let id = submission.id.clone();
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    let checks = &mut coordinator.image_checks;
    let current = &mut coordinator.state.pool.as_mut().unwrap();
    let jobs = &coordinator.state.jobs;
    let fence = &coordinator.pool_fence;
    checks
        .publishing
        .insert(id.clone(), ((Check::Absent, Vec::new(), None), 0));
    let eligible = |id: &wrq_core::JobId, host: &str| {
        jobs.get(&id.to_string())
            .is_some_and(|job| fence.allows(job, host))
    };
    assert!(!crate::pool_service::refresh_reservations(
        current, jobs, checks, eligible, 2
    ));
    checks.publishing.remove(&id);
    checks.ready.insert(
        (id, Some("0".into())),
        wrq_runner::PreparedImages::default(),
    );
    assert!(crate::pool_service::refresh_reservations(
        current, jobs, checks, eligible, 3
    ));
}

#[expect(dead_code, reason = "helper for reservation tests")]
fn reservation_config() -> wrq_core::HostConfig {
    wrq_core::HostConfig::parse(&format!(
        "lend_tla_as_pool=true\n[cpus]\ngeneral={:?}\ntla={:?}\n[memory]\ntotal='100GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true",
        (0..16).collect::<Vec<_>>(), (16..28).collect::<Vec<_>>(),
    )).unwrap()
}

#[expect(dead_code, reason = "helper for reservation tests")]
fn reservation_loads(tests: f64, lent: f64) -> wrq_core::CpuLoads {
    (0..28)
        .map(|cpu| (cpu, [if cpu < 16 { tests } else { lent }; 2]))
        .collect()
}

#[expect(dead_code, reason = "helper for reservation tests")]
fn submit_reservation_job(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
    (id, name, project): (&str, &str, &str),
    cpus: u32,
    time: u64,
    compose: &str,
) {
    let mut submission = crate::fixtures::container_submission_with_compose(id, compose).unwrap();
    submission.name = name.into();
    submission.source.project = project.into();
    submission.job_file = submission
        .job_file
        .replace("jobs.gate", &format!("jobs.{name}"))
        .replace("cpus=1", &format!("cpus={cpus}\npriority=100"));
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, time).unwrap().error.is_none());
}

#[expect(dead_code, reason = "helper for reservation tests")]
fn start_reservation_resident(
    ledger: &mut wrq_core::Ledger,
    (id, cpus, lent): (&str, u32, bool),
    at: u64,
    measured: u64,
) {
    let id = wrq_core::JobId::new(id);
    ledger
        .submit(wrq_core::JobRequest {
            id: id.clone(),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    assert_eq!(ledger.admit_next().unwrap().tests_pool.unwrap().lent, lent);
    assert!(ledger.confirm_pool_start(&id, at));
    ledger.observe_load_profile(id, "resident".into(), Some(at), None, Some(measured));
}

#[expect(dead_code, reason = "helper for reservation tests")]
fn reservation_restart_replay(saved_build_message: bool) {
    use crate::{Manager, SqliteStore, Store as _};
    use wrq_core::{JobId, Ledger};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = dir.path().join("state.sqlite");
    let root = dir.path().to_path_buf();
    let config = reservation_config();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts.get_mut("0").unwrap().ledger = Ledger::new(config);
    let open = || {
        Manager::open_pool(
            SqliteStore::open(&db).unwrap(),
            root.clone(),
            pool.clone(),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let at = 660_002;
    submit_reservation_job(
        &mut coordinator,
        ("demo-test", "test", "demo"),
        8,
        1,
        "services: {job: {build: .}}",
    );
    for name in ["gate", "clippy", "test"] {
        submit_reservation_job(
            &mut coordinator,
            (name, name, "wrq"),
            4,
            at - 10_000,
            "services: {job: {}}",
        );
    }
    if saved_build_message {
        coordinator
            .state
            .jobs
            .get_mut("demo-test")
            .unwrap()
            .progress = Some(crate::Progress {
            waiting_for: Some("building image (30 s)".into()),
            ..Default::default()
        });
    }
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let mut coordinator = open();
    let current = coordinator.state.pool.as_mut().unwrap();
    let ledger = &mut current.hosts.get_mut("0").unwrap().ledger;
    let loads = reservation_loads;
    for (id, cpus, tests, used, lent) in [
        ("tests-resident", 8, 0.0, 3_000, false),
        ("lent-resident", 4, 75.0, 2_700, true),
    ] {
        ledger.observe_cpu_loads(loads(tests, 0.0), 600_001);
        start_reservation_resident(ledger, (id, cpus, lent), 600_001, used);
    }
    ledger.observe_cpu_loads(loads(100.0 * 4.9 / 16.0, 40.0), at);
    let jobs = &coordinator.state.jobs;
    let checks = &coordinator.image_checks;
    let head = JobId::new("demo-test");
    let job = jobs.get("demo-test").unwrap();
    assert_eq!(job.submitted_ms, 1);
    assert!(super::waiting(job).is_none());
    assert_eq!(checks.admission(job), None);
    crate::pool_service::refresh_reservations(current, jobs, checks, |_, _| true, at);
    let why = current.waiting_reason("0", &head).unwrap();
    assert!(
        why.contains("needs 8, best pool has 4.1 CPUs (lent pool)"),
        "{why}"
    );
    assert!(
        current.admit_next(|_| true).is_none(),
        "the aged unprobed head must hold the 4.1 CPUs in lent"
    );
    assert!(why.contains("reserving:"), "{why}");
    for name in ["gate", "clippy", "test"] {
        let why = current.waiting_reason("0", &JobId::new(name)).unwrap();
        assert!(why.contains("held for demo-test"), "{why}");
    }

    // Give the head an exact fit in tests. Check its image first, then let
    // a follow-up trial use lent without spending the head's tests room.
    current
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .observe_cpu_loads(loads(35.0, 40.0), 960_002);
    crate::pool_service::refresh_reservations(current, jobs, checks, |_, _| true, 960_002);
    let mut probed = Vec::new();
    let allowed = current
        .clone()
        .admit_selected(|id, _| {
            probed.push(id.clone());
            id != &head
        })
        .expect("lent admission must not spend the head's tests room");
    assert_eq!(probed.first(), Some(&head));
    assert_eq!(allowed.admission.id, JobId::new("gate"));
    assert!(allowed.admission.tests_pool.unwrap().lent);

    let checks = &mut coordinator.image_checks;
    checks
        .waiting
        .insert("demo-test".into(), vec!["build-key".into()]);
    crate::pool_service::refresh_reservations(current, jobs, checks, |_, _| true, 960_002);
    assert_eq!(
        current
            .clone()
            .admit_next(|id| id != &head)
            .unwrap()
            .admission
            .id,
        JobId::new("gate")
    );
    checks.waiting.remove("demo-test");
    checks.ready.insert(
        ("demo-test".into(), Some("0".into())),
        wrq_runner::PreparedImages::default(),
    );
    crate::pool_service::refresh_reservations(current, jobs, checks, |_, _| true, 960_002);
    let started = current
        .admit_selected(|id, host| {
            checks.admission_on(jobs.get(&id.to_string()).unwrap(), Some(host)) == Some(true)
        })
        .unwrap();
    assert_eq!(started.admission.id, head);
}

#[test]
fn failed_image_build_stays_queued_until_its_records_are_published() {
    use super::{refresh, BuildLog};
    use wrq_runner::{BuildFailure, LogLine, Stream};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let submission = crate::manager_tests::submission();
    let id = submission.id.clone();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();

    let blocked = crate::build_log::path(root, &id);
    fs::create_dir_all(&blocked).unwrap();
    let message = "image build failed: fixture";
    let task = thread::spawn(move || {
        Ok((
            Check::Failed(BuildFailure {
                message: message.into(),
                tail: vec!["final build record".into()],
            }),
            vec![(
                "key/generation".into(),
                vec![LogLine {
                    sequence: 1,
                    text: "final build record".into(),
                    service: "build:".into(),
                    newline: true,
                    timestamp_ms: 0,
                    stream: Stream::Stdout,
                }],
            )],
            Some(60),
        ))
    });
    // Deliver a completed Failed probe, not a Building probe racing with the writer.
    while !task.is_finished() {
        thread::yield_now();
    }
    coordinator.image_checks.probes.insert(id.clone(), task);
    let no_probe = |_: Option<&str>, _: &crate::Job, _, _| panic!("retry publication, not probing");
    refresh(&mut coordinator, no_probe, 1).unwrap();
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(job.outcome, None);
    assert!(blocked.is_dir());
    assert!(matches!(
        coordinator.image_checks.publishing.get(&id),
        Some(((Check::Failed(_), _, _), _))
    ));

    fs::remove_dir(blocked).unwrap();
    refresh(&mut coordinator, no_probe, 2).unwrap();
    let saved = BuildLog::read(root, &id).unwrap();
    assert_eq!(saved.lines.len(), 1);
    assert_eq!(saved.lines[0].text, "final build record");
    assert_eq!(saved.retention_age_secs, Some(60));
    let tail = root.join(format!("attempts/image-builds/{id}.job-tail.sqlite"));
    let age = wrq_runner::snapshot_db::load(&tail, |db| {
        db.query_row(
            "SELECT retention_age_secs FROM failure WHERE job=?",
            [&id],
            |row| row.get::<_, i64>(0),
        )
    })
    .unwrap();
    assert_eq!(age, 60);
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Ended);
    assert_eq!(job.outcome, Some(Outcome::Error(message.into())));
}

#[test]
fn pool_pin_release_keeps_unpublished_build_records() {
    use super::{refresh, BuildLog};
    use wrq_runner::{BuildFailure, LogLine, Stream};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    let pool = coordinator.state.pool.as_mut().unwrap();
    pool.admit_selected(|_, _| false);
    assert_eq!(pool.pinned_host(&job_id), Some("0"));
    let old = "0".to_owned();
    let other = "1";
    coordinator
        .image_checks
        .probe_hosts
        .insert(id.clone(), old.clone());
    for host in [&*old, other] {
        coordinator.retention_policies.insert(
            host.into(),
            crate::historical_log::RetentionPolicy {
                retention_age_secs: 60,
                disk_floor_bytes: 0,
                log_cap_bytes: 512,
            },
        );
    }
    let batches = |generation: &str, count| {
        vec![(
            format!("key/{generation}"),
            (1..=count)
                .map(|sequence| LogLine {
                    sequence,
                    text: generation.into(),
                    service: "build:".into(),
                    newline: true,
                    timestamp_ms: 0,
                    stream: Stream::Stdout,
                })
                .collect(),
        )]
    };
    let blocked = crate::build_log::path(root, &id);
    fs::create_dir_all(&blocked).unwrap();
    coordinator.image_checks.publishing.insert(
        id.clone(),
        (
            (
                Check::Failed(BuildFailure {
                    message: "image build failed: old host".into(),
                    tail: vec!["old".into()],
                }),
                batches("old", 1),
                Some(Duration::from_secs(1)),
            ),
            512,
        ),
    );
    refresh(
        &mut coordinator,
        |_, _, _, _| panic!("no readiness retry expected"),
        1,
    )
    .unwrap();
    assert!(BuildLog::read(root, &id).is_err());
    assert!(coordinator.image_checks.publishing.contains_key(&id));

    // Advance only the old host past its contact deadline while storage remains blocked.
    coordinator.host_answered(&old, 1);
    coordinator.host_answered(other, 120_000);
    coordinator.contact_tick(120_001).unwrap();
    let released = coordinator.image_checks.release_host(&old);
    assert_eq!(released, vec![id.clone()]);
    fs::remove_dir(&blocked).unwrap();
    refresh(
        &mut coordinator,
        |_, _, _, _| panic!("old placement must not retry"),
        120_002,
    )
    .unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Queued);
    assert_eq!(BuildLog::read(root, &id).unwrap().lines[0].text, "old");
    assert_eq!(BuildLog::read(root, &id).unwrap().retention_age_secs, None);

    let pool = coordinator.state.pool.as_mut().unwrap();
    assert_eq!(pool.release_ineligible_image_pins(), vec![job_id.clone()]);
    pool.admit_selected(|_, _| false);
    assert_eq!(pool.pinned_host(&job_id), Some(other));
    coordinator
        .image_checks
        .probe_hosts
        .insert(id.clone(), other.into());
    coordinator
        .image_checks
        .publishing
        .insert(id.clone(), ((Check::Absent, batches("new", 20), None), 512));
    refresh(
        &mut coordinator,
        |_, _, _, _| panic!("no readiness retry expected"),
        120_003,
    )
    .unwrap();
    let saved = BuildLog::read(root, &id).unwrap();
    assert_eq!(saved.cursors["key/old"], 1);
    assert_eq!(saved.cursors["key/new"], 20);
    assert_eq!(saved.lines.last().unwrap().sequence, 21);
    assert_eq!(saved.lines.last().unwrap().text, "new");
    let retained = saved.retained_bytes();
    assert!(
        retained <= 512,
        "retained {retained} bytes, expected at most 512"
    );
}

#[test]
fn only_a_named_image_probe_fault_counts_as_contact() {
    for (host, answered) in [(Some("a"), true), (Some("b"), false), (None, false)] {
        let result = Err(RunnerFault {
            message: "probe fault".into(),
            safe_to_release: false,
            start_refused: false,
            host: host.map(str::to_owned),
            instance: None,
            engine_stalled_secs: None,
        }
        .into());
        assert_eq!(probe_answered("a", &result), answered);
    }
    assert!(!probe_answered(
        "a",
        &Ok((Check::Miss(None), Vec::new(), None))
    ));
}

// r[verify jobs.image-idle]
#[test]
fn image_wait_reports_idle_at_one_minute() {
    for (idle, expected) in [
        (59_999, "building image (12 m 40 s)"),
        (60_000, "building image (12 m 40 s, no output for 1 m)"),
        (660_000, "building image (12 m 40 s, no output for 11 m)"),
    ] {
        assert_eq!(
            reason(&BuildProgress {
                elapsed: Duration::from_secs(760),
                idle: Duration::from_millis(idle),
                process_running: true,
            }),
            expected
        );
    }
}

#[test]
fn image_preparation_without_a_running_build_does_not_say_building() {
    let old_runner = serde_json::json!({
        "elapsed": {"secs": 120, "nanos": 0}, "idle": {"secs": 120, "nanos": 0},
    });
    let progress = serde_json::from_value(old_runner).unwrap();
    assert_eq!(
        reason(&progress),
        "waiting for image preparation (build reserved)"
    );
}

#[test]
fn image_detection_walks_compose_tags_and_sequences() {
    let value =
        serde_norway::from_str("services: !override [{extends: {file: base.yml}}]").unwrap();
    assert!(may_build(&value));
}
