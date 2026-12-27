use super::*;
use crate::{Store, Trigger, VersionBuildQueue};
use std::{os::unix::fs::PermissionsExt, path::PathBuf, time::Instant};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const VERSION: &str = "0.1.0-0123456-20261216T000001Z";
const CANARY: &str = "fictional-auth-canary";
const HEADER: &str = "Authorization: Basic YnVpbGQ6ZmljdGlvbmFsLWF1dGgtY2FuYXJ5";

pub(crate) fn private_update(root: &Path) -> wrq_core::UpdateConfig {
    let token = root.join("fetch-token");
    fs::write(&token, format!("build:{CANARY}\n")).unwrap();
    toml::from_str(&format!(
        "repository = 'https://forge.invalid/wrq'\nbranch = 'main'\ntoken_file = '/unused'\nfetch_token_file = {token:?}\n"
    ))
    .unwrap()
}

#[test]
fn version_build_service_refuses_unusable_fetch_credentials() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = private_update(dir.path());
    let token = config.fetch_token_file.clone().unwrap();
    let refusal = |config: &wrq_core::UpdateConfig, repository, reason| {
        let error = fetch_header(Some(config), repository, &config.branch).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("runner version source: {reason}")
        );
    };
    assert!(fetch_header(None, &config.repository, &config.branch)
        .unwrap_err()
        .to_string()
        .contains("[update] is not configured"));
    refusal(
        &config,
        "https://forge.invalid/other",
        "build repository does not match [update].repository",
    );
    fs::write(&token, vec![b'x'; 4097]).unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file exceeds 4096 bytes",
    );
    fs::write(&token, [0xff]).unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file cannot be read",
    );
    config.fetch_token_file = Some(token.join("not-a-directory"));
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file cannot be read",
    );
    config.fetch_token_file = Some(token.clone());
    fs::write(&token, "\n").unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file is empty",
    );
    fs::write(&token, CANARY).unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file must contain username:token",
    );
    fs::remove_file(&token).unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file is missing",
    );
    fs::create_dir(&token).unwrap();
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file is not a regular file",
    );
    config.fetch_token_file = None;
    refusal(
        &config,
        &config.repository,
        "[update].fetch_token_file is not configured",
    );
}

fn git(root: &Path, fail: bool) -> PathBuf {
    git_for_commit(root, fail, COMMIT)
}

pub(crate) fn git_for_commit(root: &Path, fail: bool, commit: &str) -> PathBuf {
    let path = root.join("git");
    fs::write(&path, format!(r#"#!/bin/sh
case "$1" in
init) test -z "$GIT_CONFIG_VALUE_0" && mkdir -p "$GIT_DIR" && touch "$GIT_DIR/config";;
check-ref-format) test -z "$GIT_CONFIG_VALUE_0" && test "$2" = refs/heads/main;;
-c) test "$GIT_CONFIG_VALUE_0" = '{HEADER}' || exit 1
    test "$GIT_CONFIG_KEY_0" = 'http.https://forge.invalid/wrq.extraHeader' || exit 1
    test "$*" = '-c http.followRedirects=false fetch --no-tags -- https://forge.invalid/wrq refs/heads/main' || exit 1
    echo "$GIT_CONFIG_VALUE_0"
    echo '{CANARY}' >&2
    {};;
merge-base) test -z "$GIT_CONFIG_VALUE_0" && test "$3" = '{commit}';;
archive) test -z "$GIT_CONFIG_VALUE_0" && test "$4" = '{commit}' && printf source-only > "$3";;
*) exit 1;;
esac
"#, if fail { "exit 7" } else { "exit 0" })).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn version_build_service_isolates_git_and_redacts_failures() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = private_update(dir.path());
    for fail in [false, true] {
        let stage = tempfile::tempdir_in(dir.path()).unwrap();
        let git = git(dir.path(), fail);
        let build = VersionBuild::new(
            "https://forge.invalid/wrq",
            "main",
            COMMIT,
            VERSION,
            Trigger::Api,
        )
        .unwrap();
        let result = prepare(
            "trusted",
            &build,
            stage.path(),
            &AtomicBool::new(false),
            &git,
            Some(&config),
        );
        if fail {
            assert_eq!(
                result.err().unwrap().to_string(),
                "runner version source: fetch failed"
            );
        } else {
            let submission = result.unwrap();
            assert_eq!(submission.args, build.args());
            assert_redacted(&serde_json::to_string(&submission).unwrap());
            assert_eq!(
                fs::read_to_string(stage.path().join(SOURCE)).unwrap(),
                "source-only"
            );
            assert_eq!(fs::read_dir(stage.path()).unwrap().count(), 4);
            for (path, content) in [
                (
                    "docker/job-image/wrq-tools-install",
                    include_str!("../../../../../docker/job-image/wrq-tools-install"),
                ),
                (
                    "docker/job-image/wrq-tools-env",
                    include_str!("../../../../../docker/job-image/wrq-tools-env"),
                ),
            ] {
                assert_eq!(
                    fs::read_to_string(stage.path().join(path)).unwrap(),
                    content
                );
            }
        }
    }
}

#[test]
fn version_build_service_reconciles_without_blocking_the_ledger() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let (_forge_dir, _server, mut config) = crate::update_check::tests::fixture();
    config.repository = "https://forge.invalid/wrq".into();
    let red = crate::update_check::Check::Newer {
        commit: COMMIT.into(),
        gate: crate::update_check::Gate::Red,
    };
    assert!(crate::update::select_commit(None, &red, false).is_err());
    let commit = crate::update::select_commit(None, &red, true).unwrap();
    let version = crate::update::request_build(dir.path(), &config, commit, "2.3.4").unwrap();
    let id = crate::version_build::job_id(&version);
    let (entered, fetching) = mpsc::channel();
    let (release, delayed) = mpsc::channel();
    let git = git(dir.path(), false);
    let config = private_update(dir.path());
    let mut builds = Builds::start(
        dir.path(),
        BuildStore::default(),
        move |id, build, path, stop, _| {
            entered.send(()).unwrap();
            delayed.recv_timeout(Duration::from_secs(2)).unwrap();
            prepare(id, build, path, stop, &git, Some(&config))
        },
    );
    let quota = wrq_core::BuildQuota {
        cpus: 1,
        memory_mib: 512,
    };
    let until = Instant::now() + Duration::from_secs(2);
    while fetching.try_recv().is_err() {
        builds.process(&mut coordinator, &quota);
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    let mut ordinary = crate::fixtures::container_submission("ordinary").unwrap();
    let worktree = ordinary.source.worktree.clone();
    ordinary.lease = Some("lease".into());
    crate::fixtures::submit(&mut coordinator, ordinary, 1).unwrap();
    let before = coordinator.public_lease_deadline(&coordinator.state.jobs["ordinary"]);
    let mut renew = crate::Request::new("wait");
    renew.id = Some("ordinary".into());
    renew.lease = Some("lease".into());
    renew.worktree = Some(worktree);
    coordinator.handle(&renew, 2).unwrap();
    assert!(coordinator.public_lease_deadline(&coordinator.state.jobs["ordinary"]) > before);
    assert!(coordinator.state.jobs.get(&id).is_none());
    release.send(()).unwrap();
    while !builds.finished() {
        builds.process(&mut coordinator, &quota);
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    builds.finish().unwrap();
    let saved = store.load().unwrap().unwrap();
    assert_eq!(saved.jobs[&id].phase, wrq_runner::Phase::Queued);
    let ledger_id = wrq_core::JobId::new(&id);
    assert_eq!(saved.ledger.waiting_declared_cpus(&ledger_id), Some(1));
    assert_eq!(
        saved.ledger.waiting_declared_memory_mib(&ledger_id),
        Some(512)
    );
    assert_eq!(
        saved.jobs[&id].args,
        ["https://forge.invalid/wrq", "main", COMMIT, &version]
    );
    assert_redacted(&serde_json::to_string(&saved.jobs[&id]).unwrap());
}

#[test]
fn version_build_service_records_only_the_safe_fetch_failure() {
    assert_fetch_failure(false, false);
    assert_failed_promotion_rolls_back_source_failure();
    assert_fetch_failure(true, true);
    assert_fetch_failure(true, false);
}

fn assert_failed_promotion_rolls_back_source_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, dir.path());
    let build = VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let id = queue.request(build.clone()).unwrap();
    let db = store.version_build_db();
    db.execute_batch(
        "CREATE TRIGGER reject_promotion BEFORE UPDATE ON runner_version_queue
        BEGIN SELECT RAISE(ABORT, 'promotion refused'); END;",
    )
    .unwrap();
    let mut builder = FailingFetch;
    assert!(queue
        .reconcile(&mut builder)
        .unwrap_err()
        .to_string()
        .contains("promotion refused"));
    assert!(store.runner_version(VERSION).unwrap().is_none());
    assert_eq!(queue.request(build).unwrap(), id);
    db.execute_batch("DROP TRIGGER reject_promotion").unwrap();
    queue.reconcile(&mut builder).unwrap();
    assert_eq!(
        store
            .runner_version(VERSION)
            .unwrap()
            .unwrap()
            .build_failure
            .as_deref(),
        Some("runner version source: fetch failed")
    );
    assert!(queue.publication_conflict(&id).unwrap().is_none());
}

struct FailingFetch;

impl VersionBuilder for FailingFetch {
    fn ensure_job(&mut self, _: &str, _: &VersionBuild) -> Result<Job> {
        Err(SourceFailure::from_msg("fetch failed").into())
    }
}

fn assert_fetch_failure(occupied: bool, has_target: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let build = VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let queue = VersionBuildQueue::new(&store, dir.path());
    let target = dir.path().join("versions").join(VERSION);
    if has_target {
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep"), "original").unwrap();
    }
    let id = queue.request(build).unwrap();
    if occupied {
        store
            .record_runner_version(&crate::VersionRecord {
                version: VERSION.into(),
                build_failure: Some("original".into()),
                ..Default::default()
            })
            .unwrap();
    }
    let git = git(dir.path(), true);
    let config = private_update(dir.path());
    let mut builds = Builds::start(
        dir.path(),
        BuildStore::default(),
        move |id, build, path, stop, _| prepare(id, build, path, stop, &git, Some(&config)),
    );
    let until = Instant::now() + Duration::from_secs(2);
    while !builds.finished() {
        builds.process(&mut coordinator, &BuildQuota::default());
        assert!(Instant::now() < until);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    builds.finish().unwrap();
    assert!(coordinator.state.jobs.get(&id).is_none());
    let record = store.runner_version(VERSION).unwrap().unwrap();
    if occupied {
        assert_eq!(record.build_failure.as_deref(), Some("original"));
        if has_target {
            assert_eq!(fs::read_to_string(target.join("keep")).unwrap(), "original");
        }
        assert_eq!(
            queue.publication_conflict(&id).unwrap().as_deref(),
            Some("runner version source: fetch failed")
        );
    } else {
        assert_eq!(
            record.build_failure.as_deref(),
            Some("runner version source: fetch failed")
        );
    }
    assert_redacted(&serde_json::to_string(&record).unwrap());
}

#[test]
fn version_build_service_discards_failed_fetch_output() {
    const CHILD: &str = "WRQ_TEST_CAPTURE_FETCH_OUTPUT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_fetch_failure(false, false);
        println!("checked failing fetch");
        return;
    }
    let test = concat!(
        module_path!(),
        "::version_build_service_discards_failed_fetch_output"
    );
    let (_, test) = test.split_once("::").unwrap(); // libtest omits the crate name.
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(stdout.contains("checked failing fetch"));
    assert_redacted(&stdout);
    assert_redacted(&String::from_utf8_lossy(&output.stderr));
}

pub(crate) fn assert_redacted(text: &str) {
    assert!(!text.contains(CANARY));
    assert!(!text.contains(HEADER.strip_prefix("Authorization: Basic ").unwrap()));
}

#[test]
fn version_build_poll_records_the_configured_empty_fetch_file() {
    assert_poll_source_failure(false, "[update].fetch_token_file is empty");
}

#[test]
fn version_build_poll_refuses_stale_branch_when_reload_precedes_first_decision() {
    assert_poll_source_failure(true, "build branch does not match [update].branch");
}

fn assert_poll_source_failure(change_branch: bool, reason: &str) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut config = private_update(dir.path());
    let build = VersionBuild::new(
        &config.repository,
        &config.branch,
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let mut host = coordinator.state.ledger.config().clone();
    host.update = Some(config.clone());
    coordinator.state.ledger.reload(host.clone());
    let id = VersionBuildQueue::new(&store, dir.path())
        .request(build)
        .unwrap();
    let mut task = None;
    let mut next = Instant::now();
    let database = BuildStore::default();
    // Start the poll, but don't let the service answer its lookup before the reload.
    crate::service::poll_version_builds(
        &mut coordinator,
        &BuildQuota::default(),
        &mut task,
        &mut next,
        &database,
    );
    assert!(task.is_some());
    let token = config.fetch_token_file.as_ref().unwrap();
    if change_branch {
        // A missing file would mask the stale request if we opened it first.
        fs::remove_file(token).unwrap();
        config.branch = "release".into();
        host.update = Some(config);
        coordinator.state.ledger.reload(host);
    } else {
        fs::write(token, "").unwrap();
    }
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        crate::service::poll_version_builds(
            &mut coordinator,
            &BuildQuota::default(),
            &mut task,
            &mut next,
            &database,
        );
        if task.is_none() {
            break;
        }
        assert!(Instant::now() < until);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    assert!(coordinator.state.jobs.get(&id).is_none());
    let record = store.runner_version(VERSION).unwrap().unwrap();
    assert_eq!(
        record.build_failure.unwrap(),
        format!("runner version source: {reason}")
    );
}

#[test]
fn version_build_poll_replays_an_existing_job_after_a_queue_read_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let build = VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let id = VersionBuildQueue::new(&store, dir.path())
        .request(build.clone())
        .unwrap();
    let staged = tempfile::tempdir_in(dir.path()).unwrap();
    let submission = prepare(
        &id,
        &build,
        staged.path(),
        &AtomicBool::new(false),
        &git(dir.path(), false),
        Some(&private_update(dir.path())),
    )
    .unwrap();
    let quota = BuildQuota {
        cpus: 1,
        memory_mib: 512,
    };
    let job = commit(&mut coordinator, &quota, staged.path(), &submission).unwrap();
    let db = store.version_build_db();
    let slots: String = db
        .query_row("SELECT json FROM runner_version_queue", [], |row| {
            row.get(0)
        })
        .unwrap();
    db.execute("UPDATE runner_version_queue SET json='broken'", [])
        .unwrap();
    let mut task = None;
    let mut next = Instant::now();
    let database = BuildStore::default();
    let stale = dir.path().join(STAGING).join("interrupted.git");
    fs::create_dir_all(&stale).unwrap();
    crate::service::poll_version_builds(&mut coordinator, &quota, &mut task, &mut next, &database);
    let until = Instant::now() + Duration::from_secs(2);
    while !task.as_ref().unwrap().finished() {
        assert!(Instant::now() < until);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    crate::service::poll_version_builds(&mut coordinator, &quota, &mut task, &mut next, &database);
    assert!(task.is_none());
    assert!(!stale.exists());
    database
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .version_build_db()
        .execute_batch("CREATE TEMP TABLE connection_canary (id INTEGER)")
        .unwrap();
    db.execute("UPDATE runner_version_queue SET json=?1", [&slots])
        .unwrap();
    let revision = coordinator.revision;
    let mut replay = Builds::start(dir.path(), Arc::clone(&database), |_, _, _, _, _| {
        panic!("replay must not fetch")
    });
    while !replay.finished() {
        replay.process(&mut coordinator, &quota);
        assert!(Instant::now() < until);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    replay.finish().unwrap();
    assert!(database
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .version_build_db()
        .prepare("SELECT id FROM connection_canary")
        .is_ok());
    assert_eq!(coordinator.revision, revision);
    assert_eq!(coordinator.state.jobs[&id].tree, job.tree);
    assert!(job.tree.join(SOURCE).is_file());
}

#[test]
fn version_build_replay_refuses_a_legacy_job_at_the_reserved_id() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let queue = VersionBuildQueue::new(&store, dir.path());
    let id = queue
        .request(
            VersionBuild::new(
                "https://forge.invalid/wrq",
                "main",
                COMMIT,
                VERSION,
                Trigger::Api,
            )
            .unwrap(),
        )
        .unwrap();
    let mut legacy = coordinator.state.jobs.values().next().unwrap().clone();
    legacy.id.clone_from(&id);
    legacy.phase = wrq_runner::Phase::Ended;
    legacy.outcome = Some(wrq_runner::Outcome::Passed);
    coordinator.state.jobs.insert(id.clone(), legacy);
    let mut task = Builds::start(dir.path(), BuildStore::default(), |_, _, _, _, _| {
        panic!("collision must not fetch")
    });
    let until = Instant::now() + Duration::from_secs(2);
    while !task.finished() {
        task.process(&mut coordinator, &BuildQuota::default());
        assert!(Instant::now() < until);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    task.finish().unwrap();
    assert!(queue.publication_conflict(&id).unwrap().is_some());
    assert!(store.runner_version(VERSION).unwrap().is_none());
}

#[test]
fn version_build_commit_rolls_back_a_refused_ledger_write_and_can_retry() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_build BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'refused build'); END;").unwrap();
    let id = "runner-version-rollback";
    let build = VersionBuild::new(
        "https://forge.invalid/wrq",
        "main",
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let staged = tempfile::tempdir_in(dir.path()).unwrap();
    let submission = prepare(
        id,
        &build,
        staged.path(),
        &AtomicBool::new(false),
        &git(dir.path(), false),
        Some(&private_update(dir.path())),
    )
    .unwrap();
    let revision = coordinator.revision;
    let waiting = coordinator.state.ledger.waiting_ids();
    let quota = BuildQuota {
        cpus: 1,
        memory_mib: 512,
    };
    let error = commit(&mut coordinator, &quota, staged.path(), &submission)
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("refused build"));
    assert_eq!(coordinator.revision, revision);
    assert_eq!(coordinator.state.ledger.waiting_ids(), waiting);
    assert!(coordinator.state.jobs.get(id).is_none());
    db.execute_batch("DROP TRIGGER refuse_build").unwrap();
    let retry = tempfile::tempdir_in(dir.path()).unwrap();
    fs::write(retry.path().join(SOURCE), "replacement").unwrap();
    let job = commit(&mut coordinator, &quota, retry.path(), &submission).unwrap();
    assert_eq!(
        fs::read_to_string(job.tree.join(SOURCE)).unwrap(),
        "replacement"
    );
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().jobs[id].phase,
        wrq_runner::Phase::Queued
    );
}

#[test]
fn version_build_service_stop_reaps_the_fetch_group() {
    let start = Instant::now();
    let error = git_step(
        Command::new("sh").args(["-c", "sleep 30 & wait"]),
        &AtomicBool::new(true),
        "fetch failed",
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "runner version fetch stopped");
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn version_build_service_refuses_a_refspec() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let build = VersionBuild::new(
        "https://forge.invalid/wrq",
        "main:refs/heads/other",
        COMMIT,
        VERSION,
        Trigger::Api,
    )
    .unwrap();
    let mut config = private_update(dir.path());
    config.branch = build.args()[1].into();
    let error = prepare(
        "trusted",
        &build,
        dir.path(),
        &AtomicBool::new(false),
        Path::new("git"),
        Some(&config),
    )
    .err()
    .unwrap();
    assert_eq!(
        error.to_string(),
        "runner version source: validate branch failed"
    );
}

#[test]
fn version_build_service_github_release_wraps_errors_as_source_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let gh_update: wrq_core::UpdateConfig = toml::from_str(
        "source = 'github-release'\nrepository = 'http://127.0.0.1:1/martynovs/wrq'\n",
    )
    .unwrap();
    let mut host_cfg = coordinator.state.ledger.config().clone();
    host_cfg.update = Some(gh_update);
    coordinator.state.ledger.reload(host_cfg);
    let (send, recv) = mpsc::channel::<Decision>();
    let quota = wrq_core::BuildQuota::default();
    let stop = AtomicBool::new(false);
    let prepare_fn =
        |_: &str,
         _: &VersionBuild,
         _: &Path,
         _: &AtomicBool,
         _: Option<&UpdateConfig>|
         -> Result<Submission> { Err(anyhow::anyhow!("github-release skips git")) };
    let mut local = Local {
        root: dir.path(),
        send,
        stop: &stop,
        prepare: &prepare_fn,
    };
    let build = VersionBuild::new(
        "http://127.0.0.1:1/martynovs/wrq",
        "",
        COMMIT,
        VERSION,
        Trigger::Person,
    )
    .unwrap();
    let handle = thread::spawn(move || {
        let decision = recv.recv().unwrap();
        decision(&mut coordinator, &quota);
    });
    let err = local.ensure_job("ver-gh-fail", &build).unwrap_err();
    assert!(err.is::<SourceFailure>(), "expected SourceFailure: {err}");
    handle.join().unwrap();
}
