use crate::{
    runner_service::AttemptLocks,
    runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
    ArchiveLimits, Manager, Request, SqliteStore, Store,
};
use std::{
    fs,
    io::Write,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use wrq_core::{JobId, QueueHold};
use wrq_runner::MockEngine;
use wrq_runner::{Phase, Runner, RunnerConfig};

struct LocalRunner(PathBuf, Runner);

impl RunnerClient for LocalRunner {
    fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        anyhow::ensure!(
            request.verb == "runner-recover",
            "expected recovery, got {}",
            request.verb
        );
        let (mut client, server) = UnixStream::pair()?;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                crate::runner_service::respond(
                    &self.0,
                    &self.1,
                    &AttemptLocks::default(),
                    &RwLock::new(()),
                    server,
                    ArchiveLimits::default(),
                );
            });
            writeln!(client, "{}", request.verb)?;
            serde_json::to_writer(&mut client, request)?;
            writeln!(client)?;
            Ok(serde_json::from_reader(client)?)
        })
    }
}

fn submit(coordinator: &mut Manager<SqliteStore>, id: &str, at: u64) {
    let mut submission = crate::manager_tests::submission();
    id.clone_into(&mut submission.id);
    submission.lease = None;
    submission.job_file = submission.job_file.replace("5s", "1h");
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'alpine:3.20', command: ['sleep', '300']}}\n",
    )]);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, at).unwrap();
}

fn build_fixture(
    root: &Path,
    config: &wrq_core::HostConfig,
    runner_config: &RunnerConfig,
) -> Vec<String> {
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let runner = Runner::open(root.join("attempts"), runner_config.clone()).unwrap();
    for id in ["finished", "running"] {
        submit(&mut coordinator, id, 1);
        let admitted = coordinator.state.ledger.admit_next().unwrap();
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.phase = Phase::Running;
        job.record_admission(&admitted, None, None);
        let attempt = crate::service::start_job(
            &crate::forge_adapter::Forgejo,
            &runner,
            job,
            &admitted,
            None,
            None,
            None,
        )
        .unwrap();
        job.host = Some(attempt.host.clone());
        job.attempt = Some(crate::model::AttemptStatus::from(&attempt));
        if id == "finished" {
            let attempt = runner.cancel(id).unwrap();
            assert_eq!(attempt.phase, Phase::Ended);
            job.phase = Phase::Ended;
            job.outcome = attempt.outcome;
            coordinator.state.ledger.finish(&JobId::new(id));
        }
    }
    for id in ["queued-first", "queued-second"] {
        submit(&mut coordinator, id, 2);
    }
    coordinator.state.ci_handles.insert(
        "forge/fixture".into(),
        crate::CiHandle {
            job: "finished".into(),
            last_seen_ms: 2,
            poll_withdrawn: false,
        },
    );
    coordinator.state.ledger.hold_queue(QueueHold {
        since: wrq_core::UnixMillis::from_millis(2),
        reason: "split".into(),
    });
    assert!(coordinator.state.ledger.hold(&JobId::new("queued-second")));
    let run = crate::RunEntry {
        run: "past-model".into(),
        key: run_key(),
        job_id: "model".into(),
        engine: "tlc".into(),
        identity: "fixture".into(),
        spec_hash: None,
        config_hash: None,
        size: None,
        host: "0".into(),
        source: coordinator.state.jobs["finished"].source.clone(),
        started_ms: 1,
        ended_ms: 2,
        outcome: wrq_runner::Outcome::Passed,
        complete: true,
        running_ms: 1,
        counts: wrq_runner::Counts::default(),
        peak_memory: 0,
        peak_disk: 0,
        written_bytes: None,
        paused_ms: 0,
    };
    coordinator.store.record_run(&run, &[]).unwrap();
    coordinator.save_now(2, "fixture").unwrap();
    let db = rusqlite::Connection::open(root.join("samples.sqlite")).unwrap();
    db.execute("INSERT INTO samples (container_id, job_id, ts_ms, cpu_usage, memory_usage) VALUES ('c', 'finished', 1, 0.5, 42)", []).unwrap();
    runner.note_runner_stop("running").unwrap();
    let ids = runner.resources("running").unwrap();
    assert_eq!(ids.len(), 1);
    ids
}

fn run_key() -> crate::RunKey {
    crate::RunKey {
        project: "test".into(),
        job: "model".into(),
        configuration: "MC".into(),
    }
}

fn pool_file(root: &Path) -> PathBuf {
    fs::write(
        root.join("host.toml"),
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'",
    )
    .unwrap();
    let path = root.join("pool.toml");
    fs::write(&path, "[mgr]\nkey_file='must-not-be-created'\n[[hosts]]\nname='0'\ncontext='fake'\nplatform='linux/amd64'\nkinds=['container','tla','quint']\nconfig='host.toml'").unwrap();
    path
}

// r[verify storage.split-preservation]
// r[verify storage.split-publication]
#[test]
fn split_state_adopts_the_running_attempt_and_preserves_history() {
    let fake = MockEngine::install();
    let fixture = tempfile::tempdir_in("../../tmp").unwrap();
    let source = fixture.path().join("combined");
    fs::create_dir(&source).unwrap();
    let source = source.canonicalize().unwrap();
    let output = fixture.path().canonicalize().unwrap().join("split");
    let alias = output.with_file_name("coordinator-alias");
    std::os::unix::fs::symlink(output.join("coordinator"), &alias).unwrap();
    let pool_config = pool_file(&source);
    let pool = crate::pool_config::read_pool(&pool_config, false)
        .unwrap()
        .pool;
    let config = pool.hosts["0"].ledger.config();
    let runner_config = RunnerConfig {
        host: "0".into(),
        ..Default::default()
    };
    let ids = build_fixture(&source, config, &runner_config);
    fs::File::create_new(source.join("coordinator.lock")).unwrap();
    let lock = fs::File::open(source.join("coordinator.lock")).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let split = || crate::split_state(&source, &output, &pool_config, "0");
    assert!(split()
        .unwrap_err()
        .to_string()
        .contains("stop the service"));
    drop(lock);
    let original = fs::read(source.join("state.sqlite")).unwrap();
    let attempts_dir = source.join("attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&attempts_dir).unwrap();
    let old_attempt = wrq_runner::AttemptStore::load_attempt(&db, "running")
        .unwrap()
        .unwrap();
    let old_samples = fs::read(source.join("samples.sqlite")).unwrap();

    let incomplete = fixture.path().join("incomplete");
    wrq_runner::AttemptStore::delete_attempt(&db, "running").unwrap();
    let refused = crate::split_state(&source, &incomplete, &pool_config, "0");
    wrq_runner::AttemptStore::save_attempt(&db, &old_attempt, old_attempt.started_ms).unwrap();
    assert!(refused
        .unwrap_err()
        .to_string()
        .contains("missing saved attempt running"));
    assert!(!incomplete.join("READY").exists());

    split().unwrap();
    assert!(
        split().is_err(),
        "a completed output must not be overwritten"
    );
    assert!(output.join("READY").is_file());
    assert!(!source.join("must-not-be-created").exists());
    assert_eq!(fs::read(source.join("state.sqlite")).unwrap(), original);
    assert_eq!(
        wrq_runner::read_attempt_readonly(&attempts_dir, "running")
            .unwrap()
            .unwrap(),
        old_attempt
    );
    assert_eq!(
        fs::read(source.join("samples.sqlite")).unwrap(),
        old_samples
    );
    let root = alias.canonicalize().unwrap();
    let store = SqliteStore::open(&alias.join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open_pool(store, alias, pool, 120_000).unwrap();
    coordinator.retain_archives().unwrap();
    assert_retained_history(&coordinator.store, &root);
    let ledger =
        |c: &Manager<SqliteStore>| c.state.pool.as_ref().unwrap().hosts["0"].ledger.clone();
    let admitted = ledger(&coordinator).running().to_vec();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, JobId::new("running"));
    assert_eq!(admitted[0].memory_mib, 128);
    assert_eq!(admitted[0].tests_pool.as_ref().unwrap().ids, [1]);
    assert_eq!(coordinator.state.jobs["running"].host.as_deref(), Some("0"));

    // Mount the copied runner root at the old runtime path so absolute Compose paths still work.
    fs::rename(&source, fixture.path().join("retired")).unwrap();
    fs::rename(output.join("runner"), &source).unwrap();
    let runner = Runner::open(source.join("attempts"), runner_config).unwrap();
    runner.maintain().unwrap();
    assert_eq!(runner.resources("running").unwrap(), ids);
    let remote = Arc::new(LocalRunner(source, runner));
    let mut remotes = Runners::new();
    remotes.insert("0".into(), remote.clone());
    let tasks = crate::pool_service::recover_admissions(&coordinator, &remotes).unwrap();
    for (id, task) in tasks {
        let result = task.join().unwrap();
        assert!(result.as_ref().unwrap().error.is_none());
        crate::pool_service::settle_task(&mut coordinator, &id, result, crate::service::now())
            .unwrap();
    }
    assert_eq!(coordinator.state.jobs["running"].phase, Phase::Running);
    assert_eq!(ledger(&coordinator).running(), admitted);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.starts_with("compose ")
                && call.split_whitespace().any(|arg| arg == "start"))
            .count(),
        2
    );
    remote.1.cancel("running").unwrap();
}

fn assert_retained_history(store: &impl Store, root: &Path) {
    assert!(!root.join("attempts").exists());
    let samples = rusqlite::Connection::open(root.join("samples.sqlite")).unwrap();
    let bytes: i64 = samples
        .query_row(
            "SELECT memory_usage FROM samples WHERE job_id='finished'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bytes, 42);
    assert_eq!(store.runs(&run_key()).unwrap()[0].run, "past-model");
    let state = store.load().unwrap().unwrap();
    let imported = state.pool.as_ref().unwrap();
    assert_eq!(imported.queue_hold().unwrap().reason, "split");
    assert!(imported.clone().release(&JobId::new("queued-second")));
    assert!(state.ci_handles.contains_key("forge/fixture"));
    assert_eq!(state.jobs["finished"].phase, Phase::Ended);
    assert_eq!(
        state.waiting_ids(),
        [JobId::new("queued-first"), JobId::new("queued-second")]
    );
    for id in ["queued-first", "queued-second"] {
        let tree = &state.jobs[id].tree;
        assert!(tree.starts_with(root.join("archives")));
        assert!(tree.join("compose.yml").is_file());
        assert!(tree.with_extension("tar.gz").is_file());
    }
}

fn queued_snapshot(root: &Path) -> (Manager<SqliteStore>, PathBuf) {
    let file = pool_file(root);
    let pool = crate::pool_config::read_pool(&file, false).unwrap().pool;
    let c = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        pool.hosts["0"].ledger.config().clone(),
        120_000,
    )
    .unwrap();
    (c, file)
}

// r[verify storage.split-image-fence]
#[test]
fn split_state_refuses_to_start_a_stranded_queue_with_image_fencing_enabled() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let source = dir.path().join("combined");
    fs::create_dir(&source).unwrap();
    let (mut c, file) = queued_snapshot(&source);
    submit(&mut c, "queued", 1);
    c.handle(&Request::new("queue-hold"), 2).unwrap();
    drop(c);
    let output = dir.path().join("split");
    let root = output.join("coordinator");
    crate::split_state(&source, &output, &file, "0").unwrap();
    let pool = crate::pool_config::read_pool(&file, false).unwrap().pool;
    let open = || {
        Manager::open_pool(
            SqliteStore::open(&root.join("state.sqlite")).unwrap(),
            root.clone(),
            pool.clone(),
            120_000,
        )
    };
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let refused = open();
    std::env::remove_var("WRQ_IMAGE_FENCE_DIR");
    assert!(refused
        .err()
        .unwrap()
        .to_string()
        .contains("WRQ_IMAGE_FENCE_DIR"));
    let mut c = open().unwrap();
    c.handle(&Request::new("queue-release"), 3).unwrap();
    drop(c);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", dir.path());
    let released = open();
    std::env::remove_var("WRQ_IMAGE_FENCE_DIR");
    assert!(released
        .err()
        .unwrap()
        .to_string()
        .contains("WRQ_IMAGE_FENCE_DIR"));
    let mut c = open().unwrap();
    let waiting = &c.state.jobs["queued"];
    assert!(c.pool_fence.allows(waiting, "0"));
    assert_eq!(
        c.state
            .pool
            .as_mut()
            .unwrap()
            .admit_next(|_| true)
            .unwrap()
            .admission
            .id,
        JobId::new("queued")
    );
}

struct ModelLaunch;

impl RunnerClient for ModelLaunch {
    fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        anyhow::ensure!(
            request.verb == "runner-start" && request.size.is_some(),
            "model launch missing size"
        );
        Ok(RunnerReply::default())
    }
}

#[test]
fn split_state_pins_queued_ci_and_restores_legacy_model_launch_size() {
    use crate::forgejo_job::{ci_job_request, CiProfile};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let source = dir.path().join("combined");
    fs::create_dir(&source).unwrap();
    let (mut c, file) = queued_snapshot(&source);
    let extra = "\n[[hosts]]\nname='other'\ncontext='fake-other'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n";
    fs::write(&file, fs::read_to_string(&file).unwrap() + extra).unwrap();
    submit(&mut c, "one-job", 1);
    let forge = wrq_core::HostConfig::parse(&(fs::read_to_string(source.join("host.toml")).unwrap() + "\n[forges.forgejo]\nkind='forgejo'\napi_url='http://fake/api/v1'\nrepositories=['o/r']\ntoken_file='/unused'")).unwrap();
    c.state.jobs.get_mut("one-job").unwrap().ci = Some(
        ci_job_request(
            "handle",
            "o/r",
            CiProfile::DEFAULT,
            forge.only_forgejo().unwrap(),
        )
        .unwrap(),
    );
    assert!(c.state.jobs["one-job"].host.is_none());
    let mut submit = Request::new("submit");
    let model = crate::manager_tests::tla_submission();
    let id = model.id.clone();
    submit.submission = Some(model);
    c.handle(&submit, 2).unwrap();
    c.state.jobs.get_mut(&id).unwrap().size = None;
    c.save_now(2, "legacy fixture").unwrap();
    drop(c);
    let output = dir.path().canonicalize().unwrap().join("split");
    let root = output.join("coordinator");
    crate::split_state(&source, &output, &file, "0").unwrap();
    let pool = crate::pool_config::read_pool(&file, false).unwrap().pool;
    let mut c = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root,
        pool,
        120_000,
    )
    .unwrap();
    let mut trial = c.state.pool.clone().unwrap();
    trial.hosts.get_mut("0").unwrap().available = false;
    assert!(trial
        .admit_next(|id| id == &JobId::new("one-job"))
        .is_none());
    assert_eq!(c.state.jobs["one-job"].host.as_deref(), Some("0"));
    // Leave CI queued while exercising the model's actual dispatch path.
    assert!(c.state.pool.as_mut().unwrap().hold(&JobId::new("one-job")));
    c.model_runners.insert("0".into(), (None, false));
    let remotes = Runners::from([("0".into(), Arc::new(ModelLaunch) as Arc<dyn RunnerClient>)]);
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut c, &remotes, &mut tasks, 3).unwrap();
    tasks.remove(&id).unwrap().join().unwrap().unwrap();
}

// r[verify storage.split-publication]
#[test]
fn split_state_refuses_corrupt_copies() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let source = dir.path().join("combined");
    fs::create_dir(&source).unwrap();
    let (mut c, pool) = queued_snapshot(&source);
    submit(&mut c, "queued", 1);
    drop(c);
    let samples = source.join("samples.sqlite");
    let attempts = source.join("attempts");
    fs::create_dir(&attempts).unwrap();
    for (index, invalid) in [samples, attempts.join("runner-id")]
        .into_iter()
        .enumerate()
    {
        fs::write(&invalid, "not valid").unwrap();
        let output = dir.path().join(format!("split-{index}"));
        let result = crate::split_state(&source, &output, &pool, "0");
        assert!(result.is_err(), "accepted {}", invalid.display());
        assert!(!output.join("READY").exists());
        fs::remove_file(invalid).unwrap();
    }
}

// r[verify storage.split-publication]
#[test]
fn split_state_refuses_unsafe_paths_and_does_not_publish_an_incomplete_copy() {
    let fixture = tempfile::tempdir_in("../../tmp").unwrap();
    let source = fixture.path().join("input");
    fs::create_dir(&source).unwrap();
    let pool = pool_file(&source);
    let output = fixture.path().join("split");
    let split = |output: &Path, host: &str| {
        crate::split_state(&source, output, &pool, host)
            .unwrap_err()
            .to_string()
    };
    assert!(split(&source.join("inside"), "0").contains("outside"));
    assert!(split(&output, "other").contains("not in the pool"));
    std::os::unix::fs::symlink(&pool, source.join("state.sqlite")).unwrap();
    assert!(split(&output, "0").contains("unexpected file type"));
    assert!(!output.join("READY").exists());
}
