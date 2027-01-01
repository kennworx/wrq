use super::*;
use crate::{ArchiveLimits, Request, Response, Switch};
use std::{
    io::Cursor,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use wrq_runner::MockEngine;

const OLD: &str = "1.0.0";
const NEW: &str = "2.0.0";

#[track_caller]
fn wait(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not become true");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn serve<T>(
    root: &Path,
    version: &str,
    switching: bool,
    client: impl FnOnce(&str) -> T,
) -> (Result<Option<Switch>>, T) {
    crate::switch_guard::reset_for_test_restart();
    std::env::set_var("WRQ_VERSION", version);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0").unwrap();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root, "local").unwrap();
    let url = format!("http://{}/api/v1/client/update", http.address());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    thread::scope(|scope| {
        let server = scope.spawn(|| {
            let ended = crate::service::serve_inner_with_poll(
                root,
                config,
                Default::default(),
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                Some(http),
                20,
                None,
                None,
                None,
            );
            fs::write(root.join("service-returned"), "").unwrap();
            ended
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wait(|| {
                ureq::get(&url)
                    .timeout(Duration::from_secs(1))
                    .call()
                    .is_ok()
            });
            wait(|| call(root, &Request::new("status")).recovering.is_none());
            let output = client(&url);
            if switching {
                wait(|| server.is_finished());
            }
            output
        }));
        stop.store(true, Ordering::Relaxed);
        let ended = server.join().unwrap();
        let output = result.unwrap_or_else(|panic| {
            if let Err(error) = &ended {
                eprintln!("service ended: {error:#}");
            }
            std::panic::resume_unwind(panic)
        });
        (ended, output)
    })
}

fn post(url: &str, body: serde_json::Value) -> (u16, serde_json::Value) {
    let (code, response) = match ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(3))
        .build()
        .post(url)
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
    {
        Ok(response) => (200, response),
        Err(ureq::Error::Status(code, response)) => (code, response),
        Err(error) => panic!("{error}"),
    };
    (
        code,
        serde_json::from_reader(response.into_reader()).unwrap(),
    )
}

fn call(root: &Path, request: &Request) -> Response {
    let mut out = Vec::new();
    let input = serde_json::to_vec(request).unwrap();
    crate::proxy(root, &request.verb, Cursor::new(input), &mut out).unwrap();
    let response: Response = serde_json::from_slice(&out).unwrap();
    assert!(response.error.is_none(), "{:?}", response.error);
    response
}

fn start_job(root: &Path) -> String {
    let mut submit = Request::new("submit");
    let mut job = crate::fixtures::container_submission("continuity").unwrap();
    job.job_file = job.job_file.replace("5s", "1m");
    job.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'alpine:3.20', command: ['sleep', '300']}}\n",
    )]);
    submit.submission = Some(job);
    let id = call(root, &submit).jobs.remove(0).id;
    wait(|| running(root) == [id.clone()]);
    id
}

fn running(root: &Path) -> Vec<String> {
    call(root, &Request::new("status"))
        .jobs
        .into_iter()
        .filter(|job| job.phase == wrq_runner::Phase::Running && job.attempt.is_some())
        .map(|job| job.id)
        .collect()
}

pub(crate) fn fixture(root: &Path, schema: u32) -> SqliteStore {
    tests::install(root, OLD, crate::LEDGER_SCHEMA, false);
    tests::install(root, NEW, schema, true);
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    db.import_versions(root, OLD).unwrap();
    db
}

fn switched(result: Result<Option<Switch>>, version: &str) {
    assert_eq!(result.unwrap().unwrap().version(), version);
}

pub(crate) fn hold_reply(root: &Path) {
    if root.join("hold-update-reply").exists() {
        fs::write(root.join("update-reply-ready"), "").unwrap();
        wait(|| !root.join("hold-update-reply").exists());
    }
}

#[test]
fn public_update_replies_before_handoff() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let _db = fixture(root, crate::LEDGER_SCHEMA);
    let (result, ()) = serve(root, OLD, true, |url| {
        let hold = root.join("hold-update-reply");
        fs::write(&hold, "").unwrap();
        thread::scope(|scope| {
            let request = scope.spawn(|| post(url, serde_json::json!({"verb":"apply"})));
            wait(|| root.join("update-reply-ready").exists());
            // The old loop could answer one queued status while draining. Give it time to
            // finish draining before testing that the handoff is still blocked.
            wrq_runner::clock::sleep_blocking(Duration::from_millis(250));
            let returned = root.join("service-returned").exists();
            let admitted = (|| -> Result<String> {
                let mut socket = UnixStream::connect(root.join("coordinator.sock"))?;
                socket.set_read_timeout(Some(Duration::from_millis(500)))?;
                writeln!(
                    socket,
                    "status\n{}",
                    serde_json::to_string(&Request::new("status"))?
                )?;
                let mut reply = String::new();
                BufReader::new(socket).read_line(&mut reply)?;
                Ok(reply)
            })();
            fs::remove_file(hold).unwrap();
            let (code, reply) = request.join().unwrap();
            assert_eq!(code, 200, "{reply}");
            assert_eq!(reply["version"], NEW);
            assert!(
                !returned,
                "handoff returned before the update reply was written"
            );
            assert!(!admitted
                .expect("service stopped before sending the apply reply")
                .is_empty());
        });
    });
    switched(result, NEW);
}

// r[verify storage.schema-rollback]
#[test]
fn public_update_apply_and_manual_rollback_keep_running_jobs() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let db = fixture(root, crate::LEDGER_SCHEMA);
    // This predecessor must be eligible for a supervised live rollback.
    fs::write(
        switch::binary_of(root, OLD),
        format!("#!/bin/sh\necho '{}'\n", crate::check_line()),
    )
    .unwrap();
    let (result, ids) = serve(root, OLD, true, |url| {
        let id = start_job(root);
        let (code, reply) = post(url, serde_json::json!({"verb":"apply"}));
        assert_eq!(code, 200, "{reply}");
        assert_eq!(reply["version"], NEW);
        vec![id]
    });
    switched(result, NEW);
    for id in 1..=11 {
        db.record_runner_version(&VersionRecord {
            version: format!("3.0.{id}"),
            build_finished_ms: Some(id),
            ..Default::default()
        })
        .unwrap();
    }
    OpenApply::activate(root, OLD, NEW).unwrap();
    let (result, ()) = serve(root, NEW, true, |url| {
        wait(|| !root.join("update-switch.sqlite").exists());
        assert_eq!(running(root), ids);
        let applied = db.runner_version(NEW).unwrap().unwrap();
        assert!(matches!(
            applied.applied_outcome,
            crate::AppliedOutcome::Applied
        ));
        assert_eq!(applied.replaces.as_deref(), Some(OLD));
        advertise_rollback();
        let writer = db.version_build_db().unchecked_transaction().unwrap();
        writer
            .execute(
                "UPDATE runner_versions SET build_finished_ms = build_finished_ms WHERE version = ?1",
                [NEW],
            )
            .unwrap();
        assert_eq!(running(root), ids);
        let (code, reply) = post(url, serde_json::json!({"verb":"rollback"}));
        assert_eq!(code, 200, "{reply}");
        assert_eq!(reply["version"], OLD);
    });
    switched(result, OLD);
    assert!(!switch::binary_of(root, NEW)
        .with_file_name(switch::FAILED)
        .exists());
    assert!(matches!(
        db.runner_version(NEW).unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::Applied
    ));
    super::settle_manual_rollback(root, Some(OLD)).unwrap();
    let (result, ()) = serve(root, OLD, false, |url| {
        wait(|| call(root, &Request::new("status")).recovering.is_none());
        let status: serde_json::Value =
            serde_json::from_reader(ureq::get(url).call().unwrap().into_reader()).unwrap();
        assert_eq!(status["history"][0]["version"], NEW);
        assert!(status["history"][0]["applied_outcome"]["rolled_back"].is_string());
        assert_eq!(running(root), ids);
        let mut cancel = Request::new("cancel");
        cancel.id = Some(ids[0].clone());
        call(root, &cancel);
        let mut status = Request::new("status");
        status.id = cancel.id;
        wait(|| call(root, &status).jobs[0].phase == wrq_runner::Phase::Ended);
    });
    assert!(result.unwrap().is_none());
    let record = db.runner_version(NEW).unwrap().unwrap();
    assert!(
        matches!(record.applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason.contains("requested by operator"))
    );
    assert!(switch::newer_than(root, OLD).unwrap().is_none());
}

#[test]
fn public_update_health_failure_starts_predecessor_and_records_reason() {
    use std::{os::unix::fs::PermissionsExt, process::Command};
    const TARGET_ROOT: &str = "WRQ_TEST_PUBLIC_UPDATE_TARGET_ROOT";
    if let Some(root) = std::env::var_os(TARGET_ROOT) {
        let _fake = MockEngine::install();
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        )
        .unwrap();
        let result = crate::service::serve(
            Path::new(&root),
            config,
            Default::default(),
            120_000,
            ArchiveLimits::default(),
            &Arc::default(),
            None,
        );
        panic!(
            "expected failed health check to exec predecessor: {:?}",
            result.err()
        );
    }
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let db = fixture(root, crate::LEDGER_SCHEMA);
    let (result, id) = serve(root, OLD, true, |url| {
        let id = start_job(root);
        let (code, reply) = post(url, serde_json::json!({"verb":"apply"}));
        assert_eq!(code, 200, "{reply}");
        id
    });
    switched(result, NEW);
    let containers = fake.docker(&["ps", "-q", "--filter", &format!("label=wrq.job={id}")]);
    assert_eq!(containers.code, 0);
    let container = std::str::from_utf8(&containers.stdout).unwrap().trim();
    assert!(!container.is_empty());
    assert_eq!(fake.docker(&["rm", "--force", container]).code, 0);
    OpenApply::activate(root, OLD, NEW).unwrap();
    let predecessor = switch::binary_of(root, OLD);
    fs::write(&predecessor, "#!/bin/sh\nexit 23\n").unwrap();
    fs::set_permissions(&predecessor, fs::Permissions::from_mode(0o755)).unwrap();
    let target = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "updates::update_apply::public_tests::public_update_health_failure_starts_predecessor_and_records_reason"])
        .env(TARGET_ROOT, root)
        .env("WRQ_VERSION", NEW)
        .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
        .output().unwrap();
    assert_eq!(target.status.code(), Some(23), "{target:?}");
    let record = db.runner_version(NEW).unwrap().unwrap();
    let crate::AppliedOutcome::RolledBack(reason) = record.applied_outcome else {
        panic!("the failed health check was not settled");
    };
    assert!(
        reason.contains(&format!("admitted Job {id} was lost")),
        "{reason}"
    );
    assert_eq!(
        fs::read_to_string(switch::binary_of(root, NEW).with_file_name(switch::FAILED))
            .unwrap()
            .trim(),
        reason
    );
    assert!(!root.join("update-switch.sqlite").exists());
}

#[test]
fn public_update_refuses_during_prune_apply() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let _db = fixture(root, crate::LEDGER_SCHEMA);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root);
    let (result, ()) = serve(root, OLD, false, |url| {
        crate::base_prune_tests::delay_call(&fake, root, "image ls");
        thread::scope(|scope| {
            let prune = scope.spawn(|| {
                let mut request = Request::new("images-base-prune");
                request.id = Some("prune".into());
                call(root, &request)
            });
            wait(|| root.join("inventory").exists());
            let (code, reply) = post(url, serde_json::json!({"verb":"apply"}));
            fs::write(root.join("release"), "").unwrap();
            assert!(prune.join().unwrap().image_plan.is_some());
            assert_eq!(code, 400, "{reply}");
            assert!(
                reply.to_string().contains("image prune apply is in flight"),
                "{reply}"
            );
            assert!(!root.join("update-switch.sqlite").exists());
        });
    });
    assert!(result.unwrap().is_none());
}

#[test]
fn public_update_refuses_during_image_build() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let _db = fixture(root, crate::LEDGER_SCHEMA);
    crate::base_prune_tests::delay_call(&fake, root, "build --force-rm");
    let (result, ()) = serve(root, OLD, false, |url| {
        let mut request = Request::new("submit");
        let mut job = crate::fixtures::container_submission("building").unwrap();
        job.job_file
            .push_str("\nimage='test'\ntools=false\n[images.test]\ndockerfile='Dockerfile'\n");
        job.archive = crate::archive_tests::archive_files(&[
            (
                "compose.yml",
                "services: {job: {image: 'unused.invalid/test'}}\n",
            ),
            ("Dockerfile", "FROM alpine:3.20\n"),
        ]);
        request.submission = Some(job);
        let id = call(root, &request).jobs.remove(0).id;
        wait(|| root.join("inventory").exists());
        let (code, reply) = post(url, serde_json::json!({"verb":"apply"}));
        let mut cancel = Request::new("cancel");
        cancel.id = Some(id);
        call(root, &cancel);
        fs::write(root.join("release"), "").unwrap();
        wait(|| root.join("call-finished").exists());
        assert_eq!(code, 400, "{reply}");
        assert!(
            reply.to_string().contains("image build is in flight"),
            "{reply}"
        );
        assert!(!root.join("update-switch.sqlite").exists());
    });
    assert!(result.unwrap().is_none());
    let images = fake.docker(&["image", "ls", "--quiet", "--no-trunc"]);
    assert_eq!(images.code, 0);
    for tag in std::str::from_utf8(&images.stdout).unwrap().lines() {
        assert_eq!(fake.docker(&["image", "rm", "--force", tag]).code, 0);
    }
}

#[test]
fn public_update_schema_confirmation_and_restart() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let db = fixture(root, crate::LEDGER_SCHEMA + 1);
    let (result, ()) = serve(root, OLD, true, |url| {
        let (code, reply) = post(url, serde_json::json!({"verb":"apply", "version": NEW}));
        assert_eq!(code, 400, "{reply}");
        assert!(reply.to_string().contains("explicit schema confirmation"));
        assert!(!root.join("ledger-backups").exists());
        let (code, reply) = post(
            url,
            serde_json::json!({"verb":"apply", "version": NEW, "confirm_schema": true}),
        );
        assert_eq!(code, 200, "{reply}");
    });
    switched(result, NEW);
    // Restart the predecessor before the target has taken over.
    let (result, ()) = serve(root, OLD, false, |url| {
        advertise_rollback();
        let (code, reply) = post(url, serde_json::json!({"verb":"rollback"}));
        assert_eq!(code, 400, "{reply}");
        assert!(reply.to_string().contains("no recorded predecessor"));
    });
    assert!(result.unwrap().is_none());
    assert!(!root.join("update-switch.sqlite").exists());
    assert!(
        matches!(db.runner_version(NEW).unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::RolledBack(reason) if reason.contains("restarted before the switch completed"))
    );
}

#[test]
fn public_update_rollback_requires_capable_launcher() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let db = fixture(root, crate::LEDGER_SCHEMA);
    db.record_runner_version(&VersionRecord {
        version: NEW.into(),
        replaces: Some(OLD.into()),
        applied_outcome: crate::AppliedOutcome::Applied,
        ..Default::default()
    })
    .unwrap();
    let (result, ()) = serve(root, NEW, false, |url| {
        let (code, reply) = post(url, serde_json::json!({"verb":"rollback"}));
        assert_eq!(code, 400, "{reply}");
        assert!(reply.to_string().contains("restart the unit"), "{reply}");
        assert!(!root.join("ledger-backups").exists());
        assert!(!root.join("update-rollback.sqlite").exists());
    });
    assert!(result.unwrap().is_none());
    assert!(matches!(
        db.runner_version(NEW).unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::Applied
    ));
}

fn advertise_rollback() {
    std::env::set_var(crate::handover::TOKEN_ENV, "fixture");
    std::env::set_var(crate::HANDOVER_SUPPORTED, "1");
    std::env::set_var(crate::HANDOVER_ROLLBACK, "1");
}

// r[verify storage.schema-rollback]
#[test]
fn public_update_rollback_checks_committed_schema() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = &dir.path().canonicalize().unwrap();
    let db = fixture(root, crate::LEDGER_SCHEMA);
    db.record_runner_version(&VersionRecord {
        version: NEW.into(),
        replaces: Some(OLD.into()),
        applied_outcome: crate::AppliedOutcome::Applied,
        ..VersionRecord::default()
    })
    .unwrap();
    let (result, ()) = serve(root, NEW, false, |url| {
        wait(|| call(root, &Request::new("status")).recovering.is_none());
        advertise_rollback();
        for schema in [crate::LEDGER_SCHEMA - 1, crate::LEDGER_SCHEMA + 1] {
            tests::install(root, OLD, schema, false);
            let (code, reply) = post(url, serde_json::json!({"verb":"rollback"}));
            assert_eq!(code, 400, "{reply}");
            let error = reply["error"].as_str().unwrap();
            assert!(error.contains("rollback refused"), "{error}");
            assert!(
                error.contains(&format!("ledger schema {schema}")),
                "{error}"
            );
            assert!(!root.join("ledger-backups").exists());
            assert!(!root.join("update-rollback.sqlite").exists());
        }
        tests::install(root, OLD, crate::LEDGER_SCHEMA, false);
        // Model the next runner committing its migration; do not run the old binary on it.
        db.version_build_db()
            .pragma_update(None, "user_version", crate::LEDGER_SCHEMA + 1)
            .unwrap();
        let (code, reply) = post(url, serde_json::json!({"verb":"rollback"}));
        assert_eq!(code, 400, "{reply}");
        let error = reply["error"].as_str().unwrap();
        assert!(error.contains("rollback refused: ledger schema"), "{error}");
        assert!(!error.contains("fresh database"), "{error}");
        assert!(!root.join("ledger-backups").exists());
        assert!(!root.join("update-rollback.sqlite").exists());
        db.version_build_db()
            .pragma_update(None, "user_version", crate::LEDGER_SCHEMA)
            .unwrap();
    });
    assert!(result.unwrap().is_none());
}
