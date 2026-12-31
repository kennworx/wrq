#[test]
fn workflow_job_name_is_used_for_the_placed_job() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["h"]);
    jobs[0].1.name = "gate with spaces".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    assert_eq!(job.name, "gate with spaces");
    assert!(wrq_core::JobFile::parse(&job.job_file)
        .unwrap()
        .job(&job.name)
        .is_ok());
}

// r[verify ci.freeze-opt-in]
#[test]
fn workflow_label_marks_ci_freeze_ready_even_with_the_same_job_name() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["marked", "ordinary"]);
    jobs[0].1.name = "gate".into();
    jobs[1].1.name = "gate".into();
    jobs[0].1.labels.push("freeze-ready".into());
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    for (handle, expected) in [("marked", true), ("ordinary", false)] {
        let job = &saved.jobs[&ci_job_id(handle)];
        assert_eq!(job.freeze_ready(), expected, "{handle}");
        let view = crate::http_views::job(&saved, job, "local", true).unwrap();
        assert_eq!(view["freeze_ready"].as_bool(), expected.then_some(true));
    }
}

// r[verify ci.freeze-opt-in]
#[test]
fn host_freeze_ready_list_does_not_mark_a_ci_job() {
    let dir = root();
    let config = HostConfig::parse(&format!(
        "{HOST}[forges.forgejo]\nkind = 'forgejo'\napi_url='http://unused/api/v1'\nrepositories=['owner/repo']\n\
         token_file='/t'\nfreeze_ready=['old-gate']\n"
    ))
    .unwrap();
    assert_eq!(config.only_forgejo().unwrap().freeze_ready, ["old-gate"]);
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["legacy"]);
    jobs[0].1.name = "old-gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("legacy")];
    assert!(!job.freeze_ready());
}

// r[verify ci.shared-ledger]
// r[verify ci.demand-key]
#[test]
fn a_new_handle_is_queued_as_a_ci_container_job_in_the_ledger() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let problem = coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 5, FORGET_AFTER_MS)
        .unwrap();
    assert!(problem.is_none());
    let id = ci_job_id("h-1");
    let job = &coordinator.state.jobs[&id];
    assert_eq!((job.phase, job.name.as_str()), (Phase::Queued, "ci"));
    assert_eq!(job.priority, Some(200));
    assert!(!job.freeze_ready());
    assert!(job.figures_key().is_none());
    let mut keyed = job.clone();
    keyed.forgejo.as_mut().unwrap().repo_id = 42;
    keyed.ci.as_mut().unwrap().workflow_id = Some("checks.yml".into());
    let key = keyed.figures_key().unwrap();
    assert_eq!(
        key,
        crate::run_figures::FiguresKey::Ci {
            repo_id: 42,
            workflow: "checks.yml".into(),
            job: "ci".into()
        }
    );
    keyed.forgejo.as_mut().unwrap().r#ref = Some("another-branch".into());
    assert_eq!(keyed.figures_key(), Some(key));
    let mut ordinary = job.clone();
    ordinary.ci = None;
    assert!(!ordinary.freeze_ready());
    assert_eq!(job.source.project, "owner/repo");
    assert_eq!(coordinator.state.ci_handles["h-1"].job, id);
    assert_eq!(coordinator.state.ci_handles["h-2"].last_seen_ms, 5);
    // Both wait in the one ledger, in the order the poll listed them.
    assert_eq!(
        coordinator.state.ledger.waiting_ids(),
        [JobId::new(&id), JobId::new(ci_job_id("h-2"))]
    );
    // The job file and the one-file tree are what the runner starts it from.
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let declared = file.job("ci").unwrap();
    assert_eq!(
        (declared.resources.cpus, declared.service.as_str()),
        (4, "job")
    );
    assert_eq!(declared.resources.memory.bytes(), 8 << 30);
    assert_eq!(declared.timeout, Duration::from_mins(182));
    let names: Vec<_> = std::fs::read_dir(&job.tree)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["compose.yml"]);
    let compose = std::fs::read_to_string(job.tree.join("compose.yml")).unwrap();
    let document = |text: &str| serde_norway::from_str::<serde_norway::Value>(text).unwrap();
    assert_eq!(document(&compose), document(&job.ci.as_ref().unwrap().compose()));
    assert_ne!(job.tree, coordinator.state.jobs[&ci_job_id("h-2")].tree);
    // A client never sees the request, only the queue's facts.
    assert!(job.public().ci.is_none());
}

#[test]
fn a_ci_job_is_never_lent_tla_ids_even_after_a_restart() {
    let dir = root();
    let config = HostConfig::parse(
        "lend_tla_as_pool = true\n[cpus]\ngeneral = [0,1,2,3]\ntla = [8,9,10,11]\n\
         [memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n\
         [forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://unused\"\nrepositories = [\"owner/repo\"]\n\
         token_file = \"/t\"\nconfig_dir = \"/cfg\"\nimage = \"runner:1\"\n\
         registration_file = \"/t\"\npoll_interval = '1s'\n",
    )
    .unwrap();
    let mut coordinator = open(dir.path(), config.clone());
    let container = |name: &str, cpus| wrq_core::JobRequest {
        id: JobId::new(name),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(1024),
        size: None,
    };
    let mut full_submission = crate::fixtures::container_submission("full").unwrap();
    full_submission.job_file = full_submission.job_file.replace("cpus = 1", "cpus = 4");
    crate::fixtures::submit(&mut coordinator, full_submission, 0).unwrap();
    let full_admission = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(full_admission.id, JobId::new("full"));
    coordinator.state.jobs.get_mut("full").unwrap().phase = wrq_runner::Phase::Running;
    coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 5, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    coordinator
        .state
        .ledger
        .submit(container("plain", 4))
        .unwrap();
    let borrower = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(borrower.id, JobId::new("plain"));
    assert!(borrower.tests_pool.unwrap().lent);
    assert!(coordinator.state.ledger.finish(&borrower.id));

    // Simulate a job already queued by a version that did not persist the CI exclusion.
    let ci_id = ci_job_id("h-1");
    assert!(coordinator.state.ledger.withdraw(&JobId::new(&ci_id)));
    coordinator
        .state
        .ledger
        .submit(container(&ci_id, 4))
        .unwrap();
    assert!(
        coordinator
            .state
            .ledger
            .clone()
            .admit_next()
            .unwrap()
            .tests_pool
            .unwrap()
            .lent
    );
    coordinator.save_when_due(true, 6).unwrap();
    drop(coordinator);
    let mut restarted = open(dir.path(), config);
    assert!(restarted.state.ledger.admit_next().is_none());
}

// r[verify ci.forge-claim]
#[test]
fn a_handle_polled_again_or_after_a_restart_starts_nothing_new() {
    let dir = root();
    let config = host("http://unused", "/t", "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 0, FORGET_AFTER_MS)
        .unwrap();
    let queued = coordinator.state.ledger.waiting_ids();
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h-1", "h-2"]), 2000, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(coordinator.state.ledger.waiting_ids(), queued);
    assert_eq!(coordinator.state.ci_handles["h-1"].last_seen_ms, 2000);
    drop(coordinator);

    let mut restarted = open(dir.path(), config);
    assert_eq!(restarted.state.jobs.len(), 2);
    assert!(restarted
        .place_ci_jobs(&waiting(&["h-1", "h-2", "h-3"]), 4000, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert_eq!(restarted.state.jobs.len(), 3);
    assert_eq!(restarted.state.ledger.waiting_ids().len(), 3);
}

// r[verify ci.poll-withdrawal]
#[test]
fn incomplete_poll_preserves_queued_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&["old"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let forgejo = config.only_forgejo().unwrap();
    coordinator
        .place_ci_jobs(&poll_all(forgejo).unwrap().0, 1, FORGET_AFTER_MS)
        .unwrap();
    *fake.fail.lock().unwrap() = Some(500);
    assert!(poll_all(forgejo).is_err());
    *fake.fail.lock().unwrap() = None;
    *fake.handles.lock().unwrap() = (0..50).map(|i| format!("handle-{i}")).collect();
    let (polled, complete) = poll_all(forgejo).unwrap();
    assert!(!complete);
    coordinator
        .apply_ci_poll(&polled, complete, FORGET_AFTER_MS + 2, FORGET_AFTER_MS)
        .unwrap();
    assert!(coordinator.state.jobs.contains_key(&ci_job_id("handle-0")));
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);
}

fn wait_for_poll(poller: &CiPoller) {
    let start = Instant::now();
    while !poller.poll_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
}

fn drive_named_polls(
    poller: &mut dyn crate::forge_adapter::ForgePolling,
    coordinator: &mut Manager<SqliteStore>,
    now: u64,
    ready: impl Fn(&Manager<SqliteStore>) -> bool,
) {
    let start = Instant::now();
    while !ready(coordinator) {
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "named polls did not converge at {now}"
        );
        poller.step(coordinator, now);
        std::thread::yield_now();
    }
}

// r[verify ci.forge-identity]
#[tokio::test(start_paused = true)]
#[expect(
    clippy::too_many_lines,
    reason = "exercise collisions, withdrawal and recovery in a single two-forge fixture"
)]
async fn two_named_forgejo_polls_keep_identical_handles_separate() {
    use crate::forge_adapter::{ForgeLifecycle, Forgejo};

    let dir = root();
    let a = FakeForgejo::start(&["same"]);
    let b = FakeForgejo::start(&["same"]);
    *a.repository.lock().unwrap() = Some("owner/repo");
    *b.repository.lock().unwrap() = Some("other/repo");
    *a.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();

    let token = token_file(dir.path());
    let table = |name, url: &str| {
        format!(
            "[forges.{name}]\nkind='forgejo'\napi_url={url:?}\nrepositories=['owner/repo']\n\
         token_file={token:?}\nregistration_file={token:?}\npoll_interval='1s'\n"
        )
    };
    let a_table = table("alpha", &a.url);
    let b_table = table("beta", &b.url);
    let text = format!("{HOST}{a_table}{b_table}{GITHUB_ONLY}");
    let mut coordinator = open(dir.path(), HostConfig::parse(&text).unwrap());
    let mut poller = Forgejo.poller();
    drive_named_polls(poller.as_mut(), &mut coordinator, 1, |c| {
        c.state.jobs.len() == 2
    });
    let id = |name| {
        coordinator
            .state
            .jobs
            .values()
            .find(|job| job.forgejo.as_ref().unwrap().forge_name.as_deref() == Some(name))
            .unwrap()
            .id
            .clone()
    };
    let (a_id, b_id) = (id("alpha"), id("beta"));
    assert_ne!(
        coordinator.state.jobs[&a_id]
            .ci
            .as_ref()
            .unwrap()
            .config_file,
        coordinator.state.jobs[&b_id]
            .ci
            .as_ref()
            .unwrap()
            .config_file,
    );

    tokio::time::advance(Duration::from_secs(1)).await;
    drive_named_polls(poller.as_mut(), &mut coordinator, 1001, |c| {
        c.state
            .jobs
            .values()
            .all(|job| job.waiting_figures_key().is_some())
            && c.state
                .ci_handles
                .values()
                .all(|handle| handle.last_seen_ms == 1001)
    });
    let a_key = coordinator.state.jobs[&a_id].waiting_figures_key().unwrap();
    let b_key = coordinator.state.jobs[&b_id].waiting_figures_key().unwrap();
    assert_ne!(a_key, b_key);
    let b_source = coordinator.state.jobs[&b_id].forgejo.clone().unwrap();
    assert_eq!(b_source.project, "other/repo");
    assert_eq!(
        coordinator.state.jobs[&a_id]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "owner/repo"
    );
    assert_eq!(b.repository_requests.load(Ordering::SeqCst), 1);

    a.handles.lock().unwrap().clear();
    *b.fail.lock().unwrap() = Some(500);
    let later = FORGET_AFTER_MS + 2001;
    tokio::time::advance(crate::forge_adapter::FORGET_AFTER + Duration::from_secs(1)).await;
    drive_named_polls(poller.as_mut(), &mut coordinator, later, |c| {
        c.state.jobs[&a_id].phase == Phase::Ended
    });
    assert_eq!(coordinator.state.ledger.waiting_ids(), [JobId::new(&b_id)]);
    assert_eq!(
        coordinator.state.jobs[&b_id].forgejo.as_ref(),
        Some(&b_source)
    );
    assert_eq!(
        coordinator.state.ci_handles.values().next().unwrap().job,
        b_id
    );
    assert_eq!(coordinator.state.ci_handles.len(), 1);

    *b.fail.lock().unwrap() = None;
    a.handles.lock().unwrap().push("same".into());
    tokio::time::advance(Duration::from_secs(1)).await;
    drive_named_polls(poller.as_mut(), &mut coordinator, later + 1000, |c| {
        c.state.jobs[&a_id].phase == Phase::Queued
    });
    tokio::time::advance(Duration::from_secs(1)).await;
    drive_named_polls(poller.as_mut(), &mut coordinator, later + 2000, |c| {
        c.state.jobs[&a_id].waiting_figures_key().as_ref() == Some(&a_key)
    });
    assert_eq!(
        a.repository_requests.load(Ordering::SeqCst),
        1,
        "alpha reuses only alpha's cache"
    );
    assert_eq!(
        b.repository_requests.load(Ordering::SeqCst),
        1,
        "alpha's withdrawal does not invalidate beta's cache"
    );

    let restarted =
        settle_alpha_after_reload(coordinator, poller, &a_id, &text, &b_table, later + 3000);
    assert_eq!(restarted.state.jobs[&a_id].figures_key(), Some(a_key));
    assert_eq!(
        restarted.state.jobs[&b_id].waiting_figures_key(),
        Some(b_key)
    );
    assert_eq!(a.task_requests.load(Ordering::SeqCst), 1);
    assert_eq!(b.task_requests.load(Ordering::SeqCst), 0);
    assert_eq!(restarted.state.jobs[&b_id].phase, Phase::Queued);
}

fn settle_alpha_after_reload(
    mut coordinator: Manager<SqliteStore>,
    mut poller: Box<dyn crate::forge_adapter::ForgePolling>,
    a_id: &str,
    text: &str,
    b_table: &str,
    now: u64,
) -> Manager<SqliteStore> {
    use crate::forge_adapter::Forgejo;

    let root = coordinator.root.clone();
    let job_id = JobId::new(a_id);
    let admission = coordinator
        .state
        .ledger
        .admit_matching(|id| id == &job_id)
        .unwrap();
    let job = coordinator.state.jobs.get_mut(a_id).unwrap();
    job.record_admission(&admission, None, None);
    job.phase = Phase::Running;
    let path = root.join("host.toml");
    coordinator.config_path = Some(path.clone());
    std::fs::write(&path, format!("{HOST}{b_table}")).unwrap();
    coordinator.reload_config().unwrap();
    assert!(Forgejo::job_config(&coordinator.state, &coordinator.state.jobs[a_id]).is_none());
    poller.step(&mut coordinator, now);
    std::fs::write(&path, text).unwrap();
    coordinator.reload_config().unwrap();
    poller.finish();
    coordinator
        .store
        .save_as(&coordinator.state, "named_forge_test")
        .unwrap();
    drop(coordinator);

    let mut restarted = open(&root, HostConfig::parse(text).unwrap());
    let mut ended = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    ended["id"] = serde_json::json!(a_id);
    ended["cleaned"] = true.into();
    ended["forgejo_task"] = serde_json::json!([7, "owner/repo"]);
    restarted
        .await_forgejo(a_id, serde_json::from_value(ended).unwrap())
        .unwrap();
    let start = Instant::now();
    while restarted.state.jobs[a_id].phase != Phase::Ended {
        assert!(start.elapsed() < Duration::from_secs(1));
        restarted.collect_forgejo_ends().unwrap();
        std::thread::yield_now();
    }
    assert_eq!(
        restarted.state.jobs[a_id].outcome,
        Some(wrq_runner::Outcome::Passed)
    );
    restarted
}

#[test]
fn old_single_forge_namespace_survives_restart_with_a_second_forge() {
    use crate::forge_adapter::Forgejo;

    let dir = root();
    let mut single = host("http://alpha.invalid", "/fixture", "/cfg");
    let alpha = single.forges.remove("forgejo").unwrap();
    single.forges.insert("alpha".into(), alpha);
    let mut coordinator = open(dir.path(), single.clone());
    coordinator
        .place_ci_jobs(&waiting(&["same"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let legacy_id = ci_job_id("same");
    // Save the shape that predates the optional name and legacy namespace marker.
    coordinator.state.legacy_ci = crate::forge_adapter::LegacyCi::Unassigned;
    coordinator
        .state
        .jobs
        .get_mut(&legacy_id)
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap()
        .forge_name = None;
    coordinator
        .store
        .save_as(&coordinator.state, "legacy_forge_test")
        .unwrap();
    drop(coordinator);

    let beta = host("http://beta.invalid", "/fixture", "/cfg")
        .forges
        .remove("forgejo")
        .unwrap();
    single.forges.insert("beta".into(), beta);
    let mut coordinator = open(dir.path(), single);
    let resolved =
        Forgejo::job_config(&coordinator.state, &coordinator.state.jobs[&legacy_id]).unwrap();
    assert_eq!(resolved.api_url, "http://alpha.invalid");
    coordinator
        .apply_named_ci_poll::<Forgejo>(
            Some("beta"),
            &[],
            true,
            UnixMillis::from_millis(2),
            Duration::from_millis(1),
        )
        .unwrap();
    assert_eq!(coordinator.state.jobs[&legacy_id].phase, Phase::Queued);
    coordinator
        .apply_named_ci_poll::<Forgejo>(
            Some("beta"),
            &waiting(&["same"]),
            true,
            UnixMillis::from_millis(3),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let beta_handle = coordinator
        .state
        .ci_handles
        .iter()
        .find(|(_, known)| known.job != legacy_id)
        .unwrap()
        .0
        .clone();
    let problem = coordinator
        .apply_named_ci_poll::<Forgejo>(
            Some("alpha"),
            &waiting(&[&beta_handle]),
            true,
            UnixMillis::from_millis(4),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    assert!(problem.is_some());
    assert_eq!(coordinator.state.ci_handles[&beta_handle].last_seen_ms, 3);
    assert_eq!(coordinator.state.jobs[&legacy_id].phase, Phase::Ended);

    // A retained job uses its pinned host, even if another host now supplies intake.
    let mut pool = pool_with_ci(&["linux/amd64", "linux/amd64"], &[("0", "runner:first")]);
    pool.hosts
        .get_mut("1")
        .unwrap()
        .ledger
        .reload(coordinator.state.ledger.config().clone());
    let mut pinned = coordinator.state.jobs[&legacy_id].clone();
    pinned.host = Some("1".into());
    coordinator.state.pool = Some(pool);
    let resolved = Forgejo::job_config(&coordinator.state, &pinned).unwrap();
    assert_eq!(resolved.api_url, "http://alpha.invalid");
}
