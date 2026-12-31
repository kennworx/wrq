use super::*;
use crate::{
    update::Updates,
    update_apply::{tests::install, OpenApply},
    update_check::tests::{fixture, HEAD, OLD_VERSION},
    Job, Manager, Trigger, VersionBuild, VersionBuilder, VersionRecord,
};
use serde_json::json;
use std::fs;
use wrq_runner::{MockEngine, Outcome, Phase, Runner};

fn host(update: UpdateConfig) -> wrq_core::HostConfig {
    let mut host = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    host.update = Some(update);
    host
}

fn checked(
    updates: &mut Updates,
    root: &Path,
    config: &UpdateConfig,
    forge: &wrq_runner::test_http::Server,
    now: Instant,
    gate: &str,
    release: bool,
) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    updates.tick_at(root, Some(config), OLD_VERSION, now);
    let respond = |suffix: &str, body: serde_json::Value| {
        let request = forge.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert!(
            request.url().split('?').next().unwrap().ends_with(suffix),
            "{}",
            request.url()
        );
        request
            .respond(wrq_runner::test_http::Response::from_string(
                body.to_string(),
            ))
            .unwrap();
    };
    respond("/branches/main", json!({"commit": {"id": HEAD}}));
    respond(
        "/status",
        json!({"sha": HEAD, "statuses": [{"context": config.gate_context, "status": gate}]}),
    );
    if release {
        respond(
            &format!("/git/trees/{HEAD}"),
            json!({"sha": HEAD, "tree": [{"path": "Cargo.toml", "type": "blob", "sha": HEAD, "size": 38}]}),
        );
        respond(
            &format!("/git/blobs/{HEAD}"),
            json!({"content": STANDARD.encode("[workspace.package]\nversion = '2.3.4'\n")}),
        );
    }
    updates.join_check();
    assert!(updates.checks.latest(config).is_some());
}

#[test]
fn automatic_update_skips_build_request_during_a_manual_apply() {
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    config.autoupdate = true;
    fs::write(root.join("update-switch.json"), json!({
        "previous": OLD_VERSION, "target": "2.0.0", "schema": crate::LEDGER_SCHEMA, "admitted": []
    }).to_string()).unwrap();
    checked(
        &mut Updates::default(),
        root,
        &config,
        &forge,
        Instant::now(),
        "success",
        true,
    );
    assert!(VersionBuildQueue::new(&store, root)
        .builds()
        .unwrap()
        .is_empty());
}

struct Build<'a> {
    root: &'a Path,
    job: Job,
    schema: u32,
}

impl VersionBuilder for Build<'_> {
    fn ensure_job(&mut self, id: &str, build: &VersionBuild) -> Result<Job> {
        self.job.id = id.into();
        if self.job.outcome == Some(Outcome::Passed) {
            let scratch = tempfile::tempdir_in(self.root)?;
            install(scratch.path(), build.version(), self.schema, false);
            fs::rename(
                scratch.path().join("versions").join(build.version()),
                self.root.join(format!("candidate-{id}")),
            )?;
        }
        Ok(self.job.clone())
    }
}

#[test]
fn automatic_update_poll_skips_pool_and_pending_switch() {
    let _docker = MockEngine::install();
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    config.autoupdate = true;
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open(store, root.into(), host(config.clone()), 0).unwrap();
    let runner = Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default()).unwrap();
    let mut updates = Updates::default();
    let mut apply = ApplyLoop::default();

    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    updates.poll(&mut apply, &mut coordinator, &runner, OLD_VERSION);
    assert!(apply.task.is_none());
    assert!(!updates.checks.allows(&config));
    coordinator.state.pool = None;
    coordinator.switching_to = Some("2.0.0".into());
    updates.poll(&mut apply, &mut coordinator, &runner, OLD_VERSION);
    assert!(apply.task.is_none());
    assert!(!updates.checks.allows(&config));

    coordinator.switching_to = None;
    updates.poll(&mut apply, &mut coordinator, &runner, OLD_VERSION);
    let request = forge.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
    request
        .respond(wrq_runner::test_http::Response::from_string(
            json!({"commit": {"id": "a".repeat(40)}}).to_string(),
        ))
        .unwrap();
    updates.join_check();
    assert!(updates.checks.allows(&config));
}

fn collect(
    loop_: &mut ApplyLoop,
    coordinator: &mut Manager<SqliteStore>,
    runner: &Runner,
    checks: &Arc<Checks>,
    now: Instant,
) {
    loop_.tick(coordinator, runner, checks, now);
    let deadline = Instant::now() + Duration::from_secs(2);
    while loop_.task.as_ref().is_some_and(|task| !task.is_finished()) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    loop_.tick(coordinator, runner, checks, now);
}

#[test]
fn automatic_update_off_red_and_held_heads_do_not_build() {
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let now = Instant::now();
    let mut updates = Updates::default();
    checked(&mut updates, root, &config, &forge, now, "success", false);
    assert!(queue.builds().unwrap().is_empty());
    config.autoupdate = true;
    checked(&mut updates, root, &config, &forge, now, "failure", false);
    assert!(queue.builds().unwrap().is_empty());
    crate::update::set_hold(root, true).unwrap();
    updates.tick_at(
        root,
        Some(&config),
        OLD_VERSION,
        now + Duration::from_secs(600),
    );
    assert!(forge.try_recv().unwrap().is_none());
    assert_eq!(
        status(root, Some(&config)).unwrap().as_deref(),
        Some("held")
    );
}

fn staged(schema: u32, missing_predecessor: bool, change_policy: bool) {
    let _docker = MockEngine::install();
    std::env::set_var("WRQ_VERSION", OLD_VERSION);
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    let store = || SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, OLD_VERSION, crate::LEDGER_SCHEMA, false);
    config.autoupdate = true;
    let mut host = host(config.clone());
    let runner = Runner::open(root.join("attempts"), Default::default()).unwrap();
    let mut coordinator = Manager::open(store(), root.into(), host.clone(), 0).unwrap();
    coordinator.recovering = None;
    let lock = Arc::clone(&coordinator.admission_lock);
    let busy = lock.read().unwrap();
    let now = Instant::now();
    let mut updates = Updates::default();
    checked(&mut updates, root, &config, &forge, now, "success", true);
    let db = store();
    let queue = VersionBuildQueue::new(&db, root);
    let builds = queue.builds().unwrap();
    assert_eq!(builds.len(), 1, "busy admission must not delay builds");
    let version = &builds[0].0;
    // Recreate the scheduler before publication while retaining the same build identity.
    let mut updates = Updates::default();
    checked(&mut updates, root, &config, &forge, now, "success", false);
    assert_eq!(queue.builds().unwrap(), builds);
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    queue.reconcile(&mut Build { root, job, schema }).unwrap();
    let record = db.runner_version(version).unwrap().unwrap();
    assert!(matches!(record.trigger, Some(Trigger::Autoupdate)));
    assert!(queue.staged(version).unwrap());
    assert_eq!(
        queue.can_autobuild(&"b".repeat(40), &config).unwrap(),
        schema != crate::LEDGER_SCHEMA
    );
    let mut apply = ApplyLoop::default();
    collect(&mut apply, &mut coordinator, &runner, &updates.checks, now);
    assert!(apply.ready.is_none());
    assert!(coordinator.switching_to.is_none());
    drop(busy);
    let now = now + Duration::from_secs(1);
    crate::update::set_hold(root, true).unwrap();
    collect(&mut apply, &mut coordinator, &runner, &updates.checks, now);
    assert!(apply.ready.is_none());
    assert!(coordinator.switching_to.is_none());
    crate::update::set_hold(root, false).unwrap();
    if change_policy {
        config.gate_context = "other/gate".into();
        let restarted = SqliteStore::open(&root.join("state.sqlite")).unwrap();
        host.update = Some(config.clone());
        coordinator = Manager::open(restarted, root.into(), host.clone(), 0).unwrap();
        assert_eq!(
            coordinator.state.ledger.config().update.as_ref(),
            Some(&config)
        );
        checked(&mut updates, root, &config, &forge, now, "failure", false);
        assert!(prepare(root, &config, &updates.checks, true)
            .unwrap()
            .is_none());
        return;
    }
    if missing_predecessor {
        fs::remove_file(crate::switch::binary_of(root, OLD_VERSION)).unwrap();
    }
    collect(&mut apply, &mut coordinator, &runner, &updates.checks, now);
    if missing_predecessor {
        assert!(coordinator.switching_to.is_none());
        assert_eq!(queue.automatic().unwrap().failures, 1);
        assert!(queue.automatic().unwrap().reason.contains("bootstrap"));
        return;
    }
    if schema != crate::LEDGER_SCHEMA {
        assert!(coordinator.switching_to.is_none());
        assert!(status(root, Some(&config))
            .unwrap()
            .unwrap()
            .contains("awaiting a human"));
        assert!(!root.join("ledger-backups").exists());
        return;
    }
    assert_eq!(coordinator.switching_to.as_ref(), Some(version));
    let intent = OpenApply::read(root).unwrap().unwrap();
    assert!(intent.protects(version));
    OpenApply::activate(root, OLD_VERSION, version).unwrap();
    std::env::set_var("WRQ_VERSION", version);
    let mut restarted = Manager::open(store(), root.into(), host, 0).unwrap();
    restarted.recovering = None;
    intent.confirm_health(&mut restarted).unwrap();
    collect(
        &mut ApplyLoop::default(),
        &mut restarted,
        &runner,
        &updates.checks,
        now,
    );
    assert!(restarted.switching_to.is_none());
    assert!(queue.automatic().unwrap().target.is_none());
    assert!(status(root, Some(&config)).unwrap().is_none());
    assert!(!root.join("update-switch.json").exists());
}

#[test]
fn automatic_update_defers_a_stale_preparation_and_retries() {
    let _docker = MockEngine::install();
    std::env::set_var("WRQ_VERSION", OLD_VERSION);
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    config.autoupdate = true;
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&db, root);
    let now = Instant::now();
    checked(
        &mut Updates::default(),
        root,
        &config,
        &forge,
        now,
        "success",
        true,
    );
    let version = queue.automatic().unwrap().target.unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    queue
        .reconcile(&mut Build {
            root,
            job,
            schema: crate::LEDGER_SCHEMA,
        })
        .unwrap();
    install(root, OLD_VERSION, crate::LEDGER_SCHEMA, false);
    install(root, &version, crate::LEDGER_SCHEMA, true);
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open(store, root.into(), host(config.clone()), 0).unwrap();
    coordinator.recovering = None;
    let runner = Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default()).unwrap();
    let checks = Arc::new(Checks::default());
    let now = Instant::now();

    assert!(
        prepare(root, &config, &checks, true).unwrap().is_none(),
        "configuration no longer permits work"
    );
    let manual = checks.action.lock().unwrap();
    assert!(
        prepare(root, &config, &checks, true).unwrap().is_none(),
        "manual action owns the lock"
    );
    drop(manual);

    let prepared = PreparedApply::prepare(root, Some(&version), false).unwrap();
    let mut apply = ApplyLoop {
        ready: Some((config.clone(), prepared)),
        ..ApplyLoop::default()
    };
    let manual = checks.action.lock().unwrap();
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert!(apply.ready.is_some(), "manual action delays scheduling");
    drop(manual);

    let busy = Arc::clone(&coordinator.admission_lock);
    let admission = busy.read().unwrap();
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert!(apply.ready.is_some());
    db.version_build_db()
        .execute("DELETE FROM runner_versions WHERE version = ?1", [&version])
        .unwrap();
    let next = replacement(&config);
    let next_version = next.version().to_owned();
    queue.request_with_policy(next, Some(&config)).unwrap();
    assert_eq!(
        queue.automatic().unwrap().target.as_deref(),
        Some(next_version.as_str())
    );
    drop(admission);
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert!(apply.ready.is_none());
    assert!(coordinator.switching_to.is_none());
    assert!(OpenApply::read(root).unwrap().is_none());

    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    queue
        .reconcile(&mut Build {
            root,
            job,
            schema: crate::LEDGER_SCHEMA,
        })
        .unwrap();
    let version = next_version;
    apply.ready = Some((
        config.clone(),
        PreparedApply::prepare(root, Some(&version), false).unwrap(),
    ));
    let marker = crate::switch::binary_of(root, &version).with_file_name(crate::switch::FAILED);
    let staged = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert!(apply.ready.is_none(), "stale preparation must be discarded");
    assert!(coordinator.switching_to.is_none());
    assert!(OpenApply::read(root).unwrap().is_none());

    fs::write(marker, staged).unwrap();
    let prepared = PreparedApply::prepare(root, Some(&version), false).unwrap();
    apply.ready = Some((config, prepared));
    let (mut ci, _) = crate::runner_service_tests::submitted(root);
    ci.forgejo = Some(crate::ForgejoSource {
        forge_name: None,
        forge: "forgejo".into(),
        project: "team/repo".into(),
        repo_id: 1,
        run_id: 2,
        commit: None,
        run: None,
        r#ref: None,
        branch: None,
        branch_checked: false,
        run_url: None,
        title: None,
        workflow_id: None,
        actor: None,
        event: None,
        resolved_repository: true,
    });
    ci.phase = Phase::Running;
    coordinator.state.jobs.insert(ci.id.clone(), ci.clone());
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert!(apply.ready.is_some());
    assert!(OpenApply::read(root).unwrap().is_none());

    coordinator.state.jobs.get_mut(&ci.id).unwrap().phase = Phase::Stopping;
    let error = PreparedApply::prepare(root, Some(&version), false)
        .unwrap()
        .schedule(&mut coordinator, &runner)
        .unwrap_err();
    assert!(error.to_string().contains("team/repo"));

    coordinator.state.jobs.get_mut(&ci.id).unwrap().phase = Phase::Ended;
    apply.tick(&mut coordinator, &runner, &checks, now);
    assert_eq!(coordinator.switching_to.as_deref(), Some(version.as_str()));
}

#[test]
fn automatic_update_green_build_applies_only_when_quiet_and_is_not_reapplied() {
    staged(crate::LEDGER_SCHEMA, false, false);
}

#[test]
fn automatic_update_records_an_apply_preparation_failure() {
    staged(crate::LEDGER_SCHEMA, true, false);
}

// r[verify storage.schema-confirmation]
#[test]
fn automatic_update_schema_change_waits_for_a_human() {
    staged(crate::LEDGER_SCHEMA + 1, false, false);
}

#[test]
fn automatic_update_rejects_old_gate_authorization_after_restart() {
    staged(crate::LEDGER_SCHEMA, false, true);
}

#[test]
fn automatic_update_unhold_consumes_terminal_failure_but_keeps_in_flight_build() {
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    config.autoupdate = true;
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    checked(
        &mut Updates::default(),
        root,
        &config,
        &forge,
        Instant::now(),
        "success",
        true,
    );
    let target = queue.automatic().unwrap().target.unwrap();
    queue.reset_automatic(false).unwrap();
    assert_eq!(
        queue.automatic().unwrap().target.as_deref(),
        Some(target.as_str())
    );
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Failed(1));
    queue
        .reconcile(&mut Build {
            root,
            job,
            schema: crate::LEDGER_SCHEMA,
        })
        .unwrap();
    queue.reset_automatic(false).unwrap();
    let state = queue.settle_automatic().unwrap();
    assert_eq!(state.failures, 0);
    assert!(state.target.is_none());
}

#[test]
fn automatic_update_recovers_when_its_staged_target_history_was_trimmed() {
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    config.autoupdate = true;
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    checked(
        &mut Updates::default(),
        root,
        &config,
        &forge,
        Instant::now(),
        "success",
        true,
    );
    let target = queue.automatic().unwrap().target.unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    queue
        .reconcile(&mut Build {
            root,
            job,
            schema: crate::LEDGER_SCHEMA + 1,
        })
        .unwrap();
    store
        .version_build_db()
        .execute("DELETE FROM runner_versions WHERE version = ?1", [&target])
        .unwrap();
    assert!(queue.staged(&target).unwrap());
    assert!(queue.can_autobuild(&"b".repeat(40), &config).unwrap());
}

fn replacement(config: &UpdateConfig) -> VersionBuild {
    let commit = "b".repeat(40);
    VersionBuild::new(
        &config.repository,
        &config.branch,
        &commit,
        &format!("2.3.4-{}-20261216T000002Z", &commit[..7]),
        Trigger::Autoupdate,
    )
    .unwrap()
}

#[test]
fn automatic_update_counts_a_terminal_failure_before_replacing_its_policy() {
    let (dir, forge, mut config) = fixture();
    let root = dir.path();
    config.autoupdate = true;
    config.autoupdate_max_failures = 1.try_into().unwrap();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&db, root);
    checked(
        &mut Updates::default(),
        root,
        &config,
        &forge,
        Instant::now(),
        "success",
        true,
    );
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Failed(1));
    queue
        .reconcile(&mut Build {
            root,
            job,
            schema: crate::LEDGER_SCHEMA,
        })
        .unwrap();
    config.gate_context = "new/gate".into();
    queue
        .request_with_policy(replacement(&config), Some(&config))
        .unwrap();
    assert!(queue.builds().unwrap().is_empty());
    assert_eq!(queue.automatic().unwrap().failures, 1);
    assert!(queue.automatic().unwrap().target.is_none());
}

#[test]
fn automatic_update_stops_after_three_failures_even_after_restart() {
    let (dir, _forge, mut config) = fixture();
    config.autoupdate = true;
    let root = dir.path();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, root);
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Failed(1));
    let mut builder = Build {
        root,
        job,
        schema: crate::LEDGER_SCHEMA,
    };
    let request = |i| {
        VersionBuild::new(
            &config.repository,
            &config.branch,
            HEAD,
            &format!("2.3.4-{}-20261216T0000{i:02}Z", &HEAD[..7]),
            Trigger::Autoupdate,
        )
        .unwrap()
    };
    for i in 1..=3 {
        assert!(queue.can_autobuild(HEAD, &config).unwrap());
        queue
            .request_with_policy(request(i), Some(&config))
            .unwrap();
        queue.reconcile(&mut builder).unwrap();
        if i != 1 {
            let version = request(i).version().to_owned();
            store
                .record_runner_version(&VersionRecord {
                    version,
                    applied_outcome: AppliedOutcome::RolledBack("health check failed".into()),
                    ..Default::default()
                })
                .unwrap();
        }
        assert_eq!(queue.settle_automatic().unwrap().failures, i);
        assert_eq!(
            queue.settle_automatic().unwrap().failures,
            i,
            "never count the same outcome twice"
        );
    }
    let reopened = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&reopened, root);
    assert!(!queue.can_autobuild(HEAD, &config).unwrap());
    assert!(status(root, Some(&config))
        .unwrap()
        .unwrap()
        .contains("stopped after 3 failed updates"));
    queue.reset_automatic(false).unwrap();
    assert!(queue.can_autobuild(HEAD, &config).unwrap());
}
