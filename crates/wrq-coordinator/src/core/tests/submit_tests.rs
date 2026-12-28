use crate::{coordinator_tests::tla_submission, Coordinator, Request, SqliteStore, Store};
use wrq_core::{HostConfig, Size};
use wrq_runner::{Outcome, Phase};

fn config() -> HostConfig {
    HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='128GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\n[sizes.medium]\ncpus=2\n[sizes.big]\ncpus=4\n[tla]\ntlx_rev='abc'\nhistory_factor=2").unwrap()
}

#[test]
fn tmpfs_sizes_of_the_job_and_its_sidecar_are_added_to_admitted_memory() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let submission = crate::fixtures::container_submission_with_compose(
        "sized",
        "services:\n  job:\n    depends_on: [db]\n    tmpfs: ['/target:size=256m']\n  db:\n    tmpfs: ['/data:size=1g']\n",
    )
    .unwrap();
    coordinator.submit(&submission, 0).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(admission.memory_mib, 1408);
    let file = wrq_core::JobFile::parse(&submission.job_file).unwrap();
    let admitted_job =
        crate::service::admitted_container_job(file.job(&submission.name).unwrap(), &admission);
    assert_eq!(admitted_job.resources.memory.bytes(), 1408 << 20);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture follows the reservation through admission, cleanup and replay"
)]
fn engine_log_reserve_counts_six_services_and_releases_after_teardown() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    coordinator.state.ledger.reload(
        HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0,1,2]\n[memory]\ntotal='2GiB'\nreserve='400MiB'",
        )
        .unwrap(),
    );
    let compose = "services:
  job: {image: alpine:3.20, depends_on: [db, cache], command: ['sleep', '60']}
  db: {image: alpine:3.20, command: ['sleep', '60']}
  cache: {image: alpine:3.20, command: ['sleep', '60']}
  unused: {image: alpine:3.20}
";
    let mut submissions = Vec::new();
    for id in ["first", "second", "third"] {
        let mut submission =
            crate::fixtures::container_submission_with_compose(id, compose).unwrap();
        submission
            .job_file
            .push_str("\n[jobs.gate.sidecars.db]\n[jobs.gate.sidecars.cache]\n");
        coordinator.submit(&submission, 0).unwrap();
        submissions.push(submission);
    }
    let ledger = &mut coordinator.state.ledger;
    let first = ledger.admit_next().unwrap();
    assert_eq!(
        ledger.admit_next().unwrap().id,
        wrq_core::JobId::new("second")
    );
    assert!(
        ledger.admit_next().is_none(),
        "the log reserve is the only blocker"
    );
    let reason = ledger
        .waiting_reason(&wrq_core::JobId::new("third"))
        .unwrap();
    assert!(
        reason.contains("logs 192 MiB") && reason.contains("384 MiB"),
        "{reason}"
    );
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["log_reserve_mib"], 384);
    let waiting =
        crate::client_waiting::capture(&coordinator.state, "fixture", &Err("test".into()), 0);
    let wait = waiting["third"].first().unwrap();
    assert!(wait.short.contains("logs 192 MiB"), "{}", wait.short);
    assert!(wait.full.contains("logs 192 MiB"), "{}", wait.full);
    assert!(wait.numbers.as_ref().unwrap().estimate.is_none());

    let mount = dir.path().join("logs");
    std::fs::create_dir(&mount).unwrap();
    std::env::set_var("WRQ_JOB_LOG_MOUNT", &mount);
    let config = wrq_runner::RunnerConfig {
        log_dir: "/run/job-tmpfs/wrq".into(),
        ..Default::default()
    };
    let root = dir.path().join("runner");
    let mismatch = wrq_runner::Runner::open(root.clone(), config.clone());
    assert!(
        matches!(mismatch, Err(wrq_runner::Error::Invalid(message)) if message.contains("logs.dir"))
    );
    std::env::set_var("WRQ_JOB_LOG_HOST_DIR", &config.log_dir);
    let runner = wrq_runner::Runner::new(root, config).unwrap();
    let submission = &submissions[0];
    let tree = dir.path().join("source");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("compose.yml"), compose).unwrap();
    let file = wrq_core::JobFile::parse(&submission.job_file).unwrap();
    let attempt = runner
        .start(wrq_runner::RunRequest {
            id: &submission.id,
            tree: &tree,
            job: file.job("gate").unwrap(),
            cpu_ids: &first.cpus,
            owner: None,
            args: &[],
            project: "test",
            worktree: "/a",
            tests_pool: first.tests_pool.as_ref(),
        })
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running, "{attempt:?}");
    assert_eq!(runner.resources(&submission.id).unwrap().len(), 3);
    let job_logs = mount.join(runner.instance()).join(&submission.id);
    assert_eq!(std::fs::read_dir(&job_logs).unwrap().count(), 3);
    std::fs::write(job_logs.join("first-job.log"), "hello").unwrap();
    std::fs::write(job_logs.join("first-db.log"), "xyz").unwrap();
    let settled = runner.cancel(&submission.id).unwrap();
    assert!(settled.cleaned);
    assert!(!job_logs.exists());
    assert_eq!(
        serde_json::to_value(runner.attempt(&submission.id).unwrap()).unwrap()["log_bytes"],
        8
    );
    // Retry cleanup with only the saved snapshot left, as after an interruption.
    let mut saved = serde_json::to_value(&settled).unwrap();
    saved["cleaned"] = false.into();
    let updated: wrq_runner::Attempt = serde_json::from_value(saved).unwrap();
    wrq_runner::save_attempt_to_db(runner.directory(&submission.id).parent().unwrap(), &updated)
        .unwrap();
    let retried = runner.poll(&submission.id).unwrap();
    assert!(retried.cleaned);
    assert_eq!(retried.log_bytes, Some(8));
    coordinator
        .observed(&submission.id, Ok(retried), true)
        .unwrap();
    coordinator
        .observed(&submission.id, Ok(settled), true)
        .unwrap();
    let job = coordinator.state.jobs.get(&submission.id).unwrap();
    assert_eq!(serde_json::to_value(job).unwrap()["log_bytes"], 8);
    let view = crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap();
    assert_eq!(view["log_bytes"], 8);
    assert_eq!(
        coordinator.state.ledger.admit_next().unwrap().id,
        wrq_core::JobId::new("third")
    );
    assert!(fake
        .calls()
        .iter()
        .any(|line| line.contains(" create --build ")));
}

#[test]
fn engine_log_reserve_upgrade_counts_undeclared_compose_dependencies() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let compose = "services: {job: {depends_on: [db, cache]}, db: {}, cache: {}}";
    for id in ["first", "waiting"] {
        let submission = crate::fixtures::container_submission_with_compose(id, compose).unwrap();
        coordinator.submit(&submission, 0).unwrap();
    }
    let id = wrq_core::JobId::new("first");
    assert_eq!(coordinator.state.ledger.admit_next().unwrap().id, id);
    let mut saved = serde_json::to_value(&coordinator.state).unwrap();
    for key in ["running", "waiting"] {
        saved["ledger"][key]
            .as_array_mut()
            .unwrap()
            .first_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("log_reserve_mib");
    }
    coordinator.state = serde_json::from_value(saved.clone()).unwrap();
    coordinator.state.restore_waiting_metadata();
    assert_eq!(coordinator.state.ledger.held_log_reserve_mib(), 192);
    assert!(coordinator.state.ledger.finish(&id));
    assert_eq!(
        coordinator
            .state
            .ledger
            .admit_next()
            .unwrap()
            .log_reserve_mib,
        192
    );

    for id in ["first", "waiting"] {
        saved["jobs"][id]["tree"] = serde_json::json!(dir.path().join("missing"));
    }
    coordinator.state = serde_json::from_value(saved).unwrap();
    coordinator.state.restore_waiting_metadata();
    let ledger = &mut coordinator.state.ledger;
    assert_eq!(
        ledger.held_log_reserve_mib(),
        ledger.config().reserve_memory_mib()
    );
    assert!(ledger.finish(&id));
    assert!(ledger.admit_next().is_none());
    assert!(ledger
        .waiting_reason(&wrq_core::JobId::new("waiting"))
        .unwrap()
        .contains("logs reserve unknown"));
}

#[test]
fn tmpfs_can_make_the_job_too_large_for_usable_memory() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let submission = crate::fixtures::container_submission_with_compose(
        "too-large",
        "services: {job: {tmpfs: '/target:size=127g'}}",
    )
    .unwrap();
    let error = coordinator
        .submit(&submission, 0)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("130176 MiB") && error.contains("130048"),
        "{error}"
    );
    assert!(coordinator.state.ledger.admit_next().is_none());
}

#[test]
fn tmpfs_without_a_size_is_refused_before_admission() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let submission = crate::fixtures::container_submission_with_compose(
        "unbounded",
        "services: {job: {tmpfs: '/target:mode=0755'}}",
    )
    .unwrap();
    let error = coordinator
        .submit(&submission, 0)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("job") && error.contains("/target") && error.contains("size="),
        "{error}"
    );
    assert!(coordinator.state.ledger.admit_next().is_none());
}

#[test]
fn tmpfs_over_the_exclusive_memory_cap_names_both_sizes_and_the_cap() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let config = HostConfig::parse("exclusive_container_memory_cap_mib=64\n[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=1\n[memory]\ntotal='128GiB'\nreserve='1GiB'").unwrap();
    coordinator.state.ledger.reload(config);
    let submission = crate::fixtures::container_submission_with_compose(
        "capped",
        "services: {job: {tmpfs: '/target:size=256m'}}",
    )
    .unwrap();
    let error = coordinator
        .submit(&submission, 0)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("384 MiB (128 MiB + 256 MiB tmpfs)")
            && error.contains("above the exclusive cap 64 MiB"),
        "{error}"
    );
}

#[test]
fn ordinary_submission_cannot_claim_a_trusted_version_build_id() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let build = crate::VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        "0123456789abcdef0123456789abcdef01234567",
        "0.1.0-0123456-20261216T000001Z",
        crate::Trigger::Api,
    )
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let id = crate::VersionBuildQueue::new(&store, dir.path())
        .request(build)
        .unwrap();
    let submission = crate::fixtures::container_submission(&id).unwrap();
    let error = coordinator.submit(&submission, 0).err().unwrap();
    assert_eq!(error.to_string(), "reserved runner version job id");
    assert!(coordinator.state.jobs.get(&id).is_none());
}

#[test]
fn submitted_and_legacy_waiting_jobs_keep_their_file_name() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut state = serde_json::to_value(&coordinator.state).unwrap();
    assert_eq!(state["ledger"]["waiting"][0]["name"], "gate");
    state["ledger"]["waiting"][0]
        .as_object_mut()
        .unwrap()
        .remove("name");
    coordinator.state = serde_json::from_value(state).unwrap();
    coordinator.store.save(&coordinator.state).unwrap();
    let host = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let restored = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        host,
        100,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&restored.state.ledger).unwrap()["waiting"][0]["name"],
        "gate"
    );
}

#[test]
fn legacy_queued_tla_recovers_the_selected_size_from_its_ledger() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = tla_submission();
    submission.tla.as_mut().unwrap().size = Some(Size::Medium);
    let id = submission.id.clone();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.size = None;
    job.tla.as_mut().unwrap().size = None;
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let mut reopened = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap();
    assert_eq!(reopened.state.jobs[&id].size, Some(Size::Medium));
    assert_eq!(reopened.state.ledger.admit_next().unwrap().cpus.len(), 2);
}

/// A run of the TLA submission's job (`model`, `Spec.cfg`) in `project` that ran `running_ms`,
/// settled at `ended_ms` (its wall time is only 10 ms: a resumed run's differs from its running time).
fn history(
    coordinator: &mut Coordinator<SqliteStore>,
    project: &str,
    ended_ms: u64,
    running_ms: u64,
    complete: bool,
) {
    let mut entry = crate::store_tests::run(&format!("run-{ended_ms}"), "Spec.cfg", ended_ms);
    entry.key.project = project.into();
    entry.running_ms = running_ms;
    entry.complete = complete;
    if !complete {
        entry.outcome = Outcome::Timeout;
    }
    coordinator.store.record_run(&entry, &[]).unwrap();
}

fn open_in(dir: &tempfile::TempDir) -> Coordinator<SqliteStore> {
    Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap()
}

#[test]
fn the_start_size_reads_the_last_complete_run_of_the_job_in_its_project() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let submission = tla_submission();
    assert_eq!(submission.source.project, "test");
    // The caps are 5 min, 30 min and 3 h and the factor is 2: 150 s is exactly at the small cap.
    assert_eq!(
        coordinator.start_size(&submission).unwrap(),
        Size::Small,
        "no history"
    );
    history(&mut coordinator, "test", 1000, 150_000, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Small);
    history(&mut coordinator, "test", 2000, 150_001, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Medium);
    // The last run counts, not the longest: a shorter one after it brings the size back down.
    history(&mut coordinator, "test", 3000, 10_000, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Small);
    // A run that did not complete (timeout, failure) says nothing about how long the job takes.
    history(&mut coordinator, "test", 4000, 3_000_000, false);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Small);
    // The same job name in another project is another job.
    history(&mut coordinator, "other", 5000, 900_000, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Small);
    history(&mut coordinator, "test", 6000, 900_000, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Medium);
    history(&mut coordinator, "test", 7000, 900_001, true);
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Big);
}

#[test]
fn the_start_size_ignores_another_job_or_configuration_of_the_project() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let submission = tla_submission();
    let mut other_job = crate::store_tests::run("a", "Spec.cfg", 1000);
    other_job.key.project = "test".into();
    other_job.key.job = "another".into();
    other_job.running_ms = 900_000;
    let mut other_cfg = crate::store_tests::run("b", "Other.cfg", 1000);
    other_cfg.key.project = "test".into();
    other_cfg.running_ms = 900_000;
    coordinator.store.record_run(&other_job, &[]).unwrap();
    coordinator.store.record_run(&other_cfg, &[]).unwrap();
    assert_eq!(coordinator.start_size(&submission).unwrap(), Size::Small);
}

#[test]
fn a_declared_size_and_submit_size_win_over_the_history() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    history(&mut coordinator, "test", 1000, 200_000, true);
    let size_of = |coordinator: &mut Coordinator<SqliteStore>, submission: &crate::Submission| {
        coordinator.submit(submission, 1).unwrap().size
    };
    // Undeclared: the history decides (200 s times 2 is over the small cap).
    let mut submission = tla_submission();
    assert_eq!(size_of(&mut coordinator, &submission), Some(Size::Medium));
    // The submit size overrides the history.
    coordinator.cancel(&submission.id, 2).unwrap();
    coordinator.state.jobs.remove(&submission.id);
    submission.tla.as_mut().unwrap().size = Some(Size::Small);
    assert_eq!(size_of(&mut coordinator, &submission), Some(Size::Small));
    // A declared size wins over the history, and the submit size over the declaration.
    coordinator.cancel(&submission.id, 3).unwrap();
    coordinator.state.jobs.remove(&submission.id);
    submission.tla.as_mut().unwrap().size = None;
    submission.job_file = submission
        .job_file
        .replace("kind='tla'", "kind='tla'\nsize='big'");
    assert_eq!(size_of(&mut coordinator, &submission), Some(Size::Big));
    coordinator.cancel(&submission.id, 4).unwrap();
    coordinator.state.jobs.remove(&submission.id);
    submission.tla.as_mut().unwrap().size = Some(Size::Medium);
    assert_eq!(size_of(&mut coordinator, &submission), Some(Size::Medium));
}

#[test]
fn tla_policy_validation_and_capabilities_are_enforced_on_the_host() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap();
    let policy = coordinator
        .handle(&Request::new("capabilities"), 0)
        .unwrap()
        .tla_policy
        .unwrap();
    assert!(policy.refuse_run);
    assert_eq!(policy.tlx_rev.as_deref(), Some("abc"));
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    request.submission.as_mut().unwrap().lease = Some("foreground".into());
    assert!(coordinator
        .handle(&request, 0)
        .unwrap_err()
        .to_string()
        .contains("submit and wait"));
    request.submission.as_mut().unwrap().lease = None;
    request
        .submission
        .as_mut()
        .unwrap()
        .args
        .push("extra".into());
    coordinator.handle(&request, 0).unwrap_err();
    request.submission.as_mut().unwrap().args.clear();
    request
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .configuration = "unknown.cfg".into();
    coordinator.handle(&request, 0).unwrap_err();
    request.submission.as_mut().unwrap().tla = None;
    coordinator.handle(&request, 0).unwrap_err();
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
    let mut small = config();
    small.tla.max_bytes = 1;
    coordinator.state.ledger.reload(small);
    request.submission = Some(tla_submission());
    coordinator.handle(&request, 0).unwrap_err();
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
}

#[test]
fn another_worktree_cannot_acquire_a_live_models_foreground_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = config();
    config.tla.refuse_run = false;
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    let owner = request.submission.as_ref().unwrap().source.worktree.clone();
    coordinator.handle(&request, 0).unwrap();
    let submission = request.submission.as_mut().unwrap();
    submission.source.worktree = "/other".into();
    submission.lease = Some("lease".into());
    let error = coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("job {id} belongs to worktree {owner}")
    );
    assert_eq!(
        crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION).code,
        64
    );
    assert!(coordinator.state.jobs[&id].lease.is_none());
    assert_eq!(coordinator.state.jobs[&id].references.len(), 1);
    request.submission.as_mut().unwrap().lease = None;
    coordinator.handle(&request, 2).unwrap();
    request.submission.as_mut().unwrap().lease = Some("lease".into());
    coordinator.handle(&request, 3).unwrap();
    assert_eq!(coordinator.state.jobs[&id].lease.as_deref(), Some("lease"));
    request.submission.as_mut().unwrap().source.worktree = owner;
    coordinator.handle(&request, 4).unwrap();
}

#[test]
fn optional_foreground_model_checking_owns_a_coalesced_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = config();
    config.tla.refuse_run = false;
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    request.submission.as_mut().unwrap().lease = Some("one".into());
    coordinator.handle(&request, 1).unwrap();
    assert_eq!(coordinator.state.jobs[&id].lease.as_deref(), Some("one"));
    assert_eq!(coordinator.expired(101), [id.as_str()]);
    coordinator.handle(&request, 2).unwrap();
    request.submission.as_mut().unwrap().lease = Some("two".into());
    coordinator.handle(&request, 3).unwrap_err();
    coordinator.cancel(&id, 3).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Passed);
    let reply = coordinator.handle(&request, 4).unwrap();
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Passed));
    let mut wait = Request::new("wait");
    wait.id = Some(id);
    assert_eq!(
        coordinator.handle(&wait, 5).unwrap().jobs[0].outcome,
        Some(Outcome::Passed)
    );
}

#[test]
fn cached_ended_model_persists_new_reference() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    coordinator.cancel(&id, 1).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Passed);
    coordinator.save_when_due(true, 2).unwrap();
    request.submission.as_mut().unwrap().source.worktree = "/other".into();
    coordinator.handle(&request, 3).unwrap();
    drop(coordinator);
    let restored = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert!(restored.jobs[&id]
        .references
        .iter()
        .any(|r| r.source.worktree == "/other"));
}

#[test]
fn shared_tla_content_preserves_each_scopes_latest_submission() {
    for repeat in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("state.sqlite");
        let mut coordinator = Coordinator::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config(),
            100,
        )
        .unwrap();
        let mut model = Request::new("submit");
        let mut first = tla_submission();
        let owner = repeat.then_some("alice");
        first.source.owner = owner.map(str::to_owned);
        model.submission = Some(first);
        let id = model.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&model, 0).unwrap();
        let mut container = Request::new("submit");
        container.submission = Some(crate::coordinator_tests::submission());
        container.submission.as_mut().unwrap().source.worktree = "/b".into();
        coordinator.handle(&container, 10).unwrap();
        let order = coordinator.state.ledger.waiting_ids();
        let source = &mut model.submission.as_mut().unwrap().source;
        source.worktree = "/b".into();
        source.owner = Some("bob".into());
        coordinator.handle(&model, 20).unwrap();
        let mut status = Request::new("status");
        status.id = Some(id.clone());
        status.worktree = Some("/b".into());
        let jobs = coordinator.handle(&status, 21).unwrap().jobs;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, id);
        assert_eq!(jobs[0].source.worktree, "/b");
        assert_eq!(jobs[0].source.owner.as_deref(), owner);
        assert_eq!(coordinator.state.ledger.waiting_ids(), order);
        assert_eq!(coordinator.state.jobs[&id].submitted_ms, 0);
        container.submission.as_mut().unwrap().id = "job-a".into();
        container.submission.as_mut().unwrap().source.worktree = "/a".into();
        coordinator.handle(&container, 25).unwrap();
        if repeat {
            container.submission.as_mut().unwrap().id = "job-2".into();
            container.submission.as_mut().unwrap().source.worktree = "/b".into();
            coordinator.handle(&container, 30).unwrap();
            let order = coordinator.state.ledger.waiting_ids();
            coordinator.handle(&model, 40).unwrap();
            assert_eq!(coordinator.state.ledger.waiting_ids(), order);
        }
        // Submission order survives restart, including updates to an existing reference.
        drop(coordinator);
        let mut coordinator = Coordinator::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config(),
            100,
        )
        .unwrap();
        let mut list = Request::new("ls");
        list.worktree = Some("/b".into());
        let jobs = coordinator.handle(&list, 50).unwrap().jobs;
        assert_eq!(jobs.last().unwrap().id, id);
        assert_eq!(coordinator.state.jobs[&id].references.len(), 2);
        assert_eq!(coordinator.state.jobs[&id].submitted_ms, 0);
        list.worktree = None;
        assert_eq!(
            coordinator
                .handle(&list, 50)
                .unwrap()
                .jobs
                .last()
                .unwrap()
                .id,
            if repeat { id.as_str() } else { "job-a" }
        );
        let mut cancel = Request::new("cancel");
        cancel.worktree = Some("/a".into());
        assert_eq!(coordinator.handle(&cancel, 50).unwrap().jobs[0].id, "job-a");
        cancel.worktree = Some("/b".into());
        assert_eq!(coordinator.handle(&cancel, 60).unwrap().jobs[0].id, id);
        assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
        if repeat {
            assert_eq!(coordinator.state.jobs["job-2"].phase, Phase::Queued);
        }
    }
}
