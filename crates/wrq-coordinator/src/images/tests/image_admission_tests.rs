use super::{may_build, probe_answered, reason, BuildProgress, Check, Duration};
use crate::runner_transport::RunnerFault;
use crate::{ArchiveLimits, Request, Response, Submission};
use std::{
    fs,
    io::Cursor,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Instant,
};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase};

#[test]
fn stalled_image_reservation_does_not_block_coordinator_probe_launch() {
    stalled_image_reservation(false);
}

#[test]
fn stalled_image_reservation_does_not_block_coordinator_probe_refresh() {
    stalled_image_reservation(true);
}

fn stalled_image_reservation(refresh: bool) {
    use std::sync::mpsc::channel;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs["job-1"].clone();
    let keys = coordinator.image_checks.sweep_keys();
    let wait = Duration::from_secs(2);
    if refresh {
        let probe = thread::spawn(|| {
            Ok((
                Check::Retry(wrq_runner::PreparedImages {
                    keys: [("job".into(), "key".into())].into(),
                    ..Default::default()
                }),
                Vec::new(),
                None,
            ))
        });
        let started = Instant::now();
        while !probe.is_finished() {
            assert!(started.elapsed() < wait, "fixture probe did not finish");
            thread::yield_now();
        }
        coordinator.image_checks.track(&job, || probe);
    }
    let (release, stalled) = channel();
    let (entered, reserved) = channel();
    let reservation = thread::spawn(move || {
        // Gate the reservation write at the same boundary the sweep holds while syncing it.
        let guard = keys.lock().unwrap();
        entered.send(()).unwrap();
        let _ = stalled.recv();
        guard.clone()
    });
    reserved.recv_timeout(wait).unwrap();
    let (reply, served) = channel();
    let service = thread::spawn(move || {
        if refresh {
            super::refresh(
                &mut coordinator,
                |_, _, _, _| panic!("probe retried while the reservation was writing"),
                1,
            )
            .unwrap();
        } else {
            coordinator.image_checks.track(&job, || {
                panic!("probe launched while the reservation was writing")
            });
        }
        let response = coordinator
            .handle(&Request::new("queue-status"), 1)
            .unwrap();
        let _ = reply.send(response.error);
        coordinator
    });
    let response = served.recv_timeout(wait);
    release.send(()).unwrap();
    let protected = reservation.join().unwrap();
    assert_eq!(
        response.expect("coordinator did not answer while the write was stalled"),
        None
    );
    let mut coordinator = service.join().unwrap();
    let checks = &mut coordinator.image_checks;
    let job = coordinator.state.jobs["job-1"].clone();
    let launch = || thread::spawn(|| Ok((Check::Absent, Vec::new(), None)));
    assert_eq!(checks.probes.contains_key(&job.id), refresh);
    if refresh {
        assert_eq!(protected, None, "unresolved keys stay protected");
        assert!(checks.inputs.contains_key(&job.id));
        super::refresh(&mut coordinator, |_, _, _, _| launch(), 2).unwrap();
        assert_eq!(
            *coordinator.image_checks.sweep_keys.lock().unwrap(),
            Some(["key".into()].into()),
            "retry publishes its known key"
        );
    } else {
        assert_eq!(protected, Some(Default::default()));
        checks.track_if_ready(&job, || None);
        assert_eq!(*checks.sweep_keys.lock().unwrap(), protected);
        checks.track(&job, launch);
        assert_eq!(*checks.sweep_keys.lock().unwrap(), None);
    }
    assert!(coordinator.image_checks.probes.contains_key(&job.id));
}

#[test]
fn placement_preflight_allowlists_create_inputs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = Path::new("compose.yml");
    // This guard is checked before the coordinator can send a leased prepare (and reach its marker).
    for (name, compose, expected) in [
        ("service image", "services: {job: {image: alpine:3.20}}", true),
        ("missing alias and bind", "services: {job: {image: alpine:3.20, pull_policy: if_not_present, volumes: [{type: bind, source: /data, target: /mnt}]}}", true),
        ("internal volumes", "services: {job: {image: alpine:3.20, volumes: [data:/mnt]}}\nvolumes: {data: null, scratch: {external: false}}", true),
        ("external volume", "services: {job: {image: alpine:3.20, volumes: [data:/mnt]}}\nvolumes: {data: {external: true}}", false),
        ("external network", "services: {job: {image: alpine:3.20, networks: [shared]}}\nnetworks: {shared: {external: true}}", false),
        ("internal network", "services: {job: {image: alpine:3.20, networks: [shared]}}\nnetworks: {shared: {}}", true),
        ("external config", "services: {job: {image: alpine:3.20, configs: [shared]}}\nconfigs: {shared: {external: true}}", false),
        ("external secret", "services: {job: {image: alpine:3.20, secrets: [shared]}}\nsecrets: {shared: {external: true}}", false),
        ("file config and secret", "services: {job: {image: alpine:3.20, configs: [settings], secrets: [token]}}\nconfigs: {settings: {file: settings.txt}}\nsecrets: {token: {file: token.txt}}", false),
        ("legacy external declaration", "services: {job: {image: alpine:3.20}}\nvolumes: {data: {external: {name: shared}}}", false),
        ("dynamic external declaration", "services: {job: {image: alpine:3.20}}\nvolumes: {data: {external: '${EXTERNAL}'}}", false),
        ("image mount", "services: {job: {image: alpine:3.20, volumes: [{type: image, source: other:1, target: /mnt}]}}", false),
        ("dynamic mount type", "services: {job: {image: alpine:3.20, volumes: [{type: '${TYPE}', source: other:1, target: /mnt}]}}", false),
        ("always pull", "services: {job: {image: alpine:3.20, pull_policy: always}}", false),
        ("timed refresh", "services: {job: {image: alpine:3.20, pull_policy: every_1h}}", false),
        ("platform", "services: {job: {image: alpine:3.20, platform: linux/arm64}}", false),
        ("build context", "services: {job: {image: alpine:3.20, build: {context: ., additional_contexts: {base: 'docker-image://other:1'}}}}", false),
        ("remote include", "include: ['oci://example.com/project:1']\nservices: {job: {image: alpine:3.20}}", false),
        ("extends", "services: {job: {extends: {file: other.yml, service: base}}}", false),
        ("remote extends", "services: {job: {extends: {file: 'oci://example.com/project:1', service: base}}}", false),
        ("models", "models: {example: {model: other:1}}\nservices: {job: {image: alpine:3.20, models: [example]}}", false),
        ("provider", "services: {job: {provider: {type: example, options: {image: other:1}}}}", false),
        ("unrecognized image selector", "services: {job: {image: alpine:3.20, future_image: other:1}}", false),
    ] {
        fs::write(root.path().join(path), compose).unwrap();
        assert_eq!(super::placement_preflight_supported(root.path(), path), expected, "{name}");
    }
}

#[test]
fn pool_stale_prepared_start_requeues_without_observing_an_attempt() {
    pool_stale_prepared_start(None, None, 1, false, false, false);
}

#[test]
fn pool_stale_prepared_start_requeues_a_missing_declared_base() {
    pool_stale_prepared_start(None, None, 1, false, false, true);
}

#[test]
fn pool_stale_prepared_start_with_live_reservation_requeues() {
    pool_stale_prepared_start(Some(true), None, 1, false, false, false);
}

#[test]
fn pool_stale_prepared_start_bounds_retries() {
    pool_stale_prepared_start(None, None, 4, false, false, false);
}

#[test]
fn pool_stale_prepared_start_accepts_fresh_preparation() {
    pool_stale_prepared_start(None, None, 2, false, true, false);
}

#[test]
fn pool_stale_prepared_start_does_not_retry_a_cancelled_job() {
    pool_stale_prepared_start(None, None, 1, true, false, false);
}

#[test]
fn pool_stale_prepared_start_keeps_grant_without_current_proof() {
    for fault in [
        "foreign-host",
        "foreign-instance",
        "missing-proof",
        "lost-reply",
        "prior-acceptance",
    ] {
        pool_stale_prepared_start(None, Some(fault), 1, false, false, false);
    }
    pool_stale_prepared_start(Some(false), None, 1, false, false, false);
}

#[expect(
    clippy::too_many_lines,
    reason = "Runner, reservation, and retry use one fixture"
)]
fn pool_stale_prepared_start(
    reservation: Option<bool>,
    reply_fault: Option<&'static str>,
    starts: u8,
    cancel: bool,
    accept_last: bool,
    base: bool,
) {
    use crate::runner_transport::{
        runner_result, RunnerClient, RunnerReply, RunnerRequest, Runners, FENCED_START,
    };
    use crate::Store;

    struct LocalRemote {
        root: std::path::PathBuf,
        runner: wrq_runner::Runner,
        start: &'static str,
        fault: Option<&'static str>,
    }
    impl RunnerClient for LocalRemote {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            let mut reply =
                crate::runner_service_tests::respond_to(&self.root, &self.runner, request);
            if matches!(request.verb.as_str(), "runner-start" | FENCED_START) {
                anyhow::ensure!(
                    request.verb == self.start,
                    "unexpected start verb: {}",
                    request.verb
                );
                match self.fault {
                    Some("foreign-host") => reply.host = Some("elsewhere".into()),
                    Some("foreign-instance") => reply.instance = Some("other-runner".into()),
                    Some("missing-proof") => reply.not_accepted = false,
                    Some("lost-reply") => anyhow::bail!("start reply lost"),
                    None | Some("prior-acceptance") => (),
                    fault => anyhow::bail!("unknown fixture fault: {fault:?}"),
                }
            }
            runner_result(&request.verb, reply)
        }
    }

    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let id = "queued-build";
    let mut submission = crate::fixtures::container_submission(id).unwrap();
    submission.archive = crate::archive_tests::archive_files(&[
        ("compose.yml", "services: {job: {build: .}}"),
        ("Dockerfile", "FROM alpine:3.20\n"),
    ]);
    submission.lease = None;
    if base {
        declare_fixture_base(&mut submission);
    }
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    let runner_root = root.join("runner");
    let runner = wrq_runner::Runner::open(
        runner_root.join("attempts"),
        wrq_runner::RunnerConfig {
            host: "0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let job = &coordinator.state.jobs[id];
    let file = JobFile::parse_saved(&job.job_file).unwrap();
    let (images, inputs) = runner
        .resolve_images(&job.tree, file.job(&job.name).unwrap(), id)
        .unwrap();
    let tag = inputs["job"].image(runner.instance());
    let remote = Arc::new(LocalRemote {
        root: runner_root,
        runner,
        start: if reservation.is_some() {
            FENCED_START
        } else {
            "runner-start"
        },
        fault: reply_fault,
    });
    let remotes: Runners = [("0".into(), remote.clone() as Arc<dyn RunnerClient>)].into();
    if reservation.is_some() {
        let fence_dir = root.join("image-fence");
        fs::create_dir(&fence_dir).unwrap();
        std::env::set_var("WRQ_IMAGE_FENCE_DIR", &fence_dir);
        let mut reserve = RunnerRequest::new("runner-images-reserve", id);
        reserve.image_reservation = Some("epoch".into());
        reserve.expected_host = Some("0".into());
        remote.call(&reserve).unwrap();
        crate::image_fence::record(
            &root.join("pool-image-intake.json"),
            &serde_json::json!({(id): {"epochs": {"0": "epoch"}}}),
        )
        .unwrap();
        coordinator.pool_fence = crate::pool_image_fence::PoolFence::load(&root).unwrap();
    }
    if reply_fault == Some("prior-acceptance") {
        crate::runner_service::protect_attempt(&remote.root, id).unwrap();
    }
    let mut tasks = crate::pool_service::Tasks::new();
    let component = if base { "job-base-image" } else { "job" };
    for n in 1..=starts {
        let job = &coordinator.state.jobs[id];
        fake.image_with_labels(
            &tag,
            &job.tree,
            [
                ("wrq.managed".into(), "true".into()),
                ("wrq.component".into(), component.into()),
                ("wrq.image.runner".into(), remote.runner.instance().into()),
            ]
            .into(),
        );
        let probe = crate::pool_service::image_probe(
            &remotes,
            Some("0"),
            job,
            (!base).then(|| images.clone()),
            crate::build_log::Cursors::new(),
            reservation.map(|_| "epoch".into()),
        );
        let (Check::Ready(ready), _, _) = probe.join().unwrap().unwrap() else {
            panic!("fixture image was not ready");
        };
        assert!(ready.claim.is_none());
        coordinator
            .image_checks
            .ready
            .insert((id.into(), Some("0".into())), ready);
        let fresh = accept_last && n == starts;
        if !fresh {
            assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
        }
        if reservation == Some(false) {
            fs::remove_file(root.join("image-fence/pool-epoch")).unwrap();
        }
        let now = u64::from(n) * 2;
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, now).unwrap();
        let result =
            crate::pool_service::join(tasks.remove(id).expect("pool dispatched the start"));
        if cancel {
            assert!(coordinator.cancel(id, now).unwrap());
        }
        crate::pool_service::settle_task(&mut coordinator, id, result, now + 1).unwrap();

        let state = &coordinator.state;
        let job = &state.jobs[id];
        if fresh {
            assert!(
                job.attempt.is_some(),
                "fresh start did not launch: {:?}",
                job.fault
            );
            assert!(remote.runner.has_attempt(id).unwrap());
            remote.runner.cancel(id).unwrap();
            assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
            return;
        }
        let holds_grant = reply_fault.is_some() || reservation == Some(false);
        let ended = cancel || n == 4;
        let phase = if holds_grant {
            Phase::Running
        } else if ended {
            Phase::Ended
        } else {
            Phase::Queued
        };
        assert_eq!(job.phase, phase, "{:?} {:?}", job.outcome, job.fault);
        assert!(job.attempt.is_none() && job.attempts.is_empty());
        assert!(!remote.runner.has_attempt(id).unwrap());
        assert_eq!(
            state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .running()
                .len(),
            usize::from(holds_grant)
        );
        if ended {
            let outcome = if cancel {
                Outcome::Cancelled
            } else {
                Outcome::Error("prepared image claim is stale after 3 re-preparations".into())
            };
            assert_eq!(job.outcome, Some(outcome));
        } else if !holds_grant {
            let saved = coordinator.store.load().unwrap().unwrap();
            assert_eq!(saved.jobs[id].phase, Phase::Queued);
            assert_eq!(saved.jobs[id].prepared_start_retries, Some(n));
            assert_eq!(
                super::waiting(&saved.jobs[id]).as_deref(),
                Some(super::STALE_CLAIM_WAIT)
            );
            if reservation.is_some() {
                assert_eq!(coordinator.pool_fence.token(id, "0"), Some("epoch"));
            }
        }
    }
    // This fixture obtained a Compose project during readiness but never saved an attempt.
    assert_eq!(fake.docker(&["volume", "rm", &images.project]).code, 0);
}

#[test]
fn queued_job_rebuilds_a_missing_claimed_image() {
    missing_image_at_start(true, false, 0, Some(&Outcome::Passed));
}

#[test]
fn queued_job_rebuilds_a_missing_image_without_a_claim_token() {
    missing_image_at_start(false, false, 0, Some(&Outcome::Passed));
}

#[test]
fn cancelling_a_start_with_a_missing_claimed_image_does_not_rebuild() {
    missing_image_at_start(true, false, 3, Some(&Outcome::Cancelled));
}

#[test]
fn drain_saves_the_queue_after_a_stale_prepared_start() {
    missing_image_at_start(true, false, 0, None);
}

#[test]
fn drain_requeues_a_missing_declared_base_without_saving_an_attempt() {
    missing_image_at_start(false, true, 0, None);
}

#[test]
fn queued_job_rebuilds_a_missing_declared_base() {
    missing_image_at_start(false, true, 0, Some(&Outcome::Passed));
}

#[test]
fn local_stale_prepared_start_bounds_retries() {
    missing_image_at_start(
        true,
        false,
        3,
        Some(&Outcome::Error(
            "prepared image claim is stale after 3 re-preparations".into(),
        )),
    );
}

fn missing_image_at_start(claimed: bool, base: bool, retries: u8, expected: Option<&Outcome>) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let config = wrq_runner::RunnerConfig {
        orphan_grace: Duration::ZERO,
        ..wrq_runner::RunnerConfig::default()
    };
    let runner = Arc::new(wrq_runner::Runner::open(root.join("attempts"), config).unwrap());
    let id = "queued-build";
    let mut submission = crate::fixtures::container_submission(id).unwrap();
    submission.archive = crate::archive_tests::archive_files(&[
        (
            "compose.yml",
            "services: {job: {build: ., command: [sh, -c, 'exit 0']}}",
        ),
        ("Dockerfile", "FROM alpine:3.20\n"),
    ]);
    submission.lease = None;
    submission.job_file = submission
        .job_file
        .replace("cpus=1", "cpus=2")
        .replace("memory='128MiB'", "memory='1GiB'");
    if base {
        declare_fixture_base(&mut submission);
    }
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    let reply = coordinator.handle(&request, crate::service::now()).unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let job = coordinator.state.jobs.get(id).unwrap();
    let file = JobFile::parse_saved(&job.job_file).unwrap();
    let (mut images, inputs) = runner
        .resolve_images(&job.tree, file.job(&job.name).unwrap(), id)
        .unwrap();
    let tag = inputs["job"].image(runner.instance());
    let component = if base { "job-base-image" } else { "job" };
    fake.image_with_labels(
        &tag,
        &job.tree,
        [
            ("wrq.managed".into(), "true".into()),
            ("wrq.component".into(), component.into()),
            ("wrq.image.runner".into(), runner.instance().into()),
        ]
        .into(),
    );
    if base {
        let (check, _, _) =
            super::check(&runner, job, &job.id, &Default::default(), &mut Vec::new()).unwrap();
        let super::Check::Ready(prepared) = check else {
            panic!("declared base image was not ready: {check:?}");
        };
        images = prepared;
    }
    if claimed {
        runner.claim_prepared_images(id, &mut images).unwrap();
        assert!(images.claim.is_some());
    }
    assert!(runner.claim_prepared_project(id, &images).unwrap());
    coordinator
        .image_checks
        .ready
        .insert((id.into(), None), images);
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.prepared_start_retries = (retries != 0).then_some(retries);
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);

    let mut tasks = std::collections::BTreeMap::new();
    crate::service::tick(&mut coordinator, &runner, &mut tasks, &mut 0, true, 1).unwrap();
    assert!(tasks.contains_key(id));
    let Some(expected) = expected else {
        drain_stale_start(&mut coordinator, &runner, tasks, id);
        if claimed {
            assert_eq!(
                runner.image_claims().snapshot().unwrap().claims[id].phase,
                wrq_runner::ClaimPhase::Released,
                "the abandoned Ready claim must be released without reopening the runner"
            );
        }
        assert_eq!(coordinator.state.jobs[id].prepared_start_retries, Some(1));
        runner.maintain().unwrap();
        return;
    };
    wait_for_local_finish(&mut coordinator, &runner, &mut tasks, id, expected);
    let rebuilt = *expected == Outcome::Passed;
    assert_eq!(
        fake.calls().iter().any(|call| call.starts_with("build ")),
        rebuilt
    );
    if rebuilt {
        assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
    } else {
        // No attempt owns the prepared project name; orphan maintenance reclaims it.
        runner.maintain().unwrap();
    }
}

fn wait_for_local_finish(
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
    runner: &Arc<wrq_runner::Runner>,
    tasks: &mut crate::drain::Calls,
    id: &str,
    expected: &Outcome,
) {
    if *expected == Outcome::Cancelled {
        assert!(coordinator.cancel(id, crate::service::now()).unwrap());
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        crate::service::tick(coordinator, runner, tasks, &mut 0, true, 1).unwrap();
        let job = coordinator.state.jobs.get(id).unwrap();
        if job.phase == Phase::Ended {
            assert_eq!(job.outcome.as_ref(), Some(expected));
            assert!(coordinator.state.ledger.running().is_empty());
            assert_eq!(
                job.attempts.len(),
                usize::from(*expected == Outcome::Passed)
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "job did not end: {:?}",
            job.phase
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn declare_fixture_base(submission: &mut crate::Submission) {
    submission
        .job_file
        .push_str("\nimage='fixture'\n[images.fixture]\ndockerfile='Dockerfile'\n");
}

fn drain_stale_start(
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
    runner: &wrq_runner::Runner,
    tasks: crate::drain::Calls,
    id: &str,
) {
    let mut later = crate::fixtures::container_submission("later").unwrap();
    later.job_file = later
        .job_file
        .replace("cpus=1", "cpus=2")
        .replace("memory='128MiB'", "memory='1GiB'");
    let now = crate::service::now();
    crate::fixtures::submit(coordinator, later, now).unwrap();
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    coordinator.save_now(now, "test").unwrap();
    crate::drain::drain(
        coordinator,
        tasks,
        Duration::from_secs(2),
        |attempt| panic!("unexpected runner stop mark for {attempt}"),
        |c, id, result| crate::service::observe_running(c, runner, id, result),
    )
    .unwrap();
    let mut saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    assert_eq!(
        saved.jobs[id].phase,
        Phase::Queued,
        "{:?}",
        saved.jobs[id].outcome
    );
    assert!(saved.jobs[id].attempts.is_empty());
    assert_eq!(
        super::waiting(&saved.jobs[id]).as_deref(),
        Some("preparing image again: prepared image claim is stale")
    );
    assert!(saved.ledger.running().is_empty());
    assert_eq!(
        saved.ledger.waiting_ids(),
        [wrq_core::JobId::new(id), wrq_core::JobId::new("later")]
    );
    assert!(runner.recover_attempt(id).is_err());
    let later = wrq_core::JobId::new("later");
    let grant = saved.ledger.admit_matching(|id| *id == later).unwrap();
    assert_eq!(grant.id, later);
    assert_eq!(grant.cpu_count(), 2);
    assert_eq!(grant.memory_mib, 1024);
}

#[test]
fn aging_reservation_waits_for_image_readiness() {
    use wrq_core::{JobId, JobKind, JobRequest, MemoryAging};

    let dir = tempfile::tempdir().unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let ledger = &mut pool.hosts.get_mut("0").unwrap().ledger;
    let mut config = ledger.config().clone();
    config.admission = Some(MemoryAging {
        after_ms: 1,
        max_ms: 100,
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
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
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
    coordinator: &mut crate::Coordinator<crate::SqliteStore>,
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
    use crate::{Coordinator, SqliteStore, Store as _};
    use wrq_core::{JobId, Ledger};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = dir.path().join("state.sqlite");
    let root = dir.path().to_path_buf();
    let config = reservation_config();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts.get_mut("0").unwrap().ledger = Ledger::new(config);
    let open = || {
        Coordinator::open_pool(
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
        ("ruex-test", "test", "ruex"),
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
            .get_mut("ruex-test")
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
    let head = JobId::new("ruex-test");
    let job = jobs.get("ruex-test").unwrap();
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
        assert!(why.contains("held for ruex-test"), "{why}");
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
        .insert("ruex-test".into(), vec!["build-key".into()]);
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
    checks.waiting.remove("ruex-test");
    checks.ready.insert(
        ("ruex-test".into(), Some("0".into())),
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
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let submission = crate::coordinator_tests::submission();
    let id = submission.id.clone();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();

    let staging = root.join(format!("attempts/image-builds/{id}.job-build-new"));
    fs::create_dir_all(&staging).unwrap();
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
    assert!(!staging.with_extension("job-build").exists());
    assert!(matches!(
        coordinator.image_checks.publishing.get(&id),
        Some(((Check::Failed(_), _, _), _))
    ));

    fs::remove_dir(staging).unwrap();
    refresh(&mut coordinator, no_probe, 2).unwrap();
    let saved = BuildLog::read(root, &id).unwrap();
    assert_eq!(saved.lines.len(), 1);
    assert_eq!(saved.lines[0].text, "final build record");
    assert_eq!(saved.retention_age_secs, Some(60));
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
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
    submission.lease = None;
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    let pool = coordinator.state.pool.as_mut().unwrap();
    pool.admit_selected(|_, _| false);
    assert_eq!(pool.pinned_host(&job_id), None);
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
    let staging = root.join(format!("attempts/image-builds/{id}.job-build-new"));
    fs::create_dir_all(&staging).unwrap();
    coordinator.image_checks.publishing.insert(
        id.clone(),
        (
            (
                Check::Failed(BuildFailure {
                    message: "image build failed: old host".into(),
                    tail: vec!["old".into()],
                }),
                batches("old", 1),
                Some(1),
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
    assert!(BuildLog::read(root, &id).unwrap().lines.is_empty());

    // Advance only the old host past its contact deadline while storage remains blocked.
    coordinator.host_answered(&old, 1);
    coordinator.host_answered(other, 120_000);
    coordinator.contact_tick(120_001).unwrap();
    let released = coordinator.image_checks.release_host(&old);
    assert_eq!(released, vec![id.clone()]);
    fs::remove_dir(&staging).unwrap();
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
    pool.admit_selected(|_, _| false);
    assert_eq!(pool.pinned_host(&job_id), None);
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
    let retained = fs::metadata(staging.with_extension("job-build"))
        .unwrap()
        .len();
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

#[test]
fn image_wait_reports_idle_at_one_minute() {
    for (idle, expected) in [
        (59, "building image (12 m 40 s)"),
        (660, "building image (12 m 40 s, no output for 11 m)"),
    ] {
        assert_eq!(
            reason(&BuildProgress {
                elapsed: Duration::from_secs(760),
                idle: Duration::from_secs(idle),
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

fn named_submission(id: &str, dockerfile: Option<&str>) -> Submission {
    let mut submission = crate::fixtures::container_submission(id).unwrap();
    submission.lease = None;
    submission.source.repository = Some("forge.example/team-a/checker".into());
    submission.job_file.push_str(
        "\nimage = 'checker'\ntools = false\n[images.checker]\ndockerfile = 'Checker.Dockerfile'\n",
    );
    let mut files = vec![(
        "compose.yml",
        "services: {job: {image: 'unused.invalid/checker', command: ['sh', '-c', 'echo attempt-first; echo attempt-second']}}\n",
    )];
    files.extend(dockerfile.map(|recipe| ("Checker.Dockerfile", recipe)));
    files.extend([
        (".dockerignore", "src/a\n"),
        (".containerignore/nested/rules", "src/b\n"),
        ("Checker.Dockerfile.dockerignore", "src/b\n"),
        ("src/a", "a"),
        ("src/b", "b"),
    ]);
    submission.archive = crate::archive_tests::archive_files(&files);
    submission
}

fn request(root: &Path, request: &Request) -> Response {
    wire_request(root, &request.verb, &serde_json::to_value(request).unwrap())
}

fn wire_request(root: &Path, verb: &str, request: &serde_json::Value) -> Response {
    let mut output = Vec::new();
    crate::proxy(root, verb, Cursor::new(format!("{request}\n")), &mut output).unwrap();
    serde_json::from_slice(&output).unwrap()
}

fn submit_named(root: &Path, id: &str, recipe: Option<&str>) -> Response {
    let mut submit = Request::new("submit");
    submit.submission = Some(named_submission(id, recipe));
    request(root, &submit)
}

fn await_job(root: &Path, id: &str, condition: impl Fn(&crate::Job) -> bool) -> crate::Job {
    let mut status = Request::new("status");
    status.id = Some(id.into());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let job = request(root, &status).jobs.remove(0);
        if condition(&job) {
            return job;
        }
        assert!(
            Instant::now() < deadline,
            "{id}: {:?} {:?}",
            job.phase,
            job.outcome
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(15));
    }
}

fn feed_wait(root: &Path, id: &str, after: u64) -> Response {
    let mut wait = Request::new("wait");
    wait.id = Some(id.into());
    wait.after = after;
    let mut wire = serde_json::to_value(wait).unwrap();
    wire["build_feed"] = true.into();
    let reply = wire_request(root, "wait", &wire);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    reply
}

fn replay_named(address: &str, seq: &mut u64) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let reply = crate::http_tests::get_build_feed(address, "checker-retry", *seq, 0);
        *seq = reply["next"]["seq"].as_u64().unwrap();
        if reply["stream"].is_string() || reply["ended"] == true {
            assert_eq!(reply["gap"], false);
            return reply;
        }
        assert!(Instant::now() < deadline, "waiting for replay: {reply}");
    }
}

#[test]
fn base_image_prune_refuses_after_cancelling_the_last_build_requester() {
    base_image_prune_cancelled_build(false);
}

#[test]
fn base_image_prune_keeps_obligation_without_build_settlement_proof() {
    base_image_prune_cancelled_build(true);
}

fn base_image_prune_cancelled_build(fail: bool) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    coordinator.cancel("job-1", 1001).unwrap();
    fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let old = "localhost/checker:v0";
    for i in 0..4 {
        let tag = format!("localhost/checker:v{i}");
        assert_eq!(
            fake.docker(&[
                "build",
                "--tag",
                &tag,
                "--label",
                "wrq.managed=true",
                "--label",
                "wrq.component=job-base-image",
                "--label",
                &format!("wrq.pin=v{i}"),
                "--label",
                &format!("wrq.created={i}"),
                "--",
                root.to_str().unwrap()
            ])
            .code,
            0
        );
    }
    let root_clone = root.clone();
    let old_clone = old.to_owned();
    fake.on_call(move |engine, op| {
        if op.starts_with("build ") {
            let _ = fs::write(root_clone.join("building"), "");
            while !root_clone.join("finish").exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            if engine.docker(&["image", "inspect", &old_clone]).code != 0 {
                return Some(Err(std::io::Error::other("base image missing")));
            }
            if root_clone.join("fail-build").exists() {
                return Some(Err(std::io::Error::other("simulated build failure")));
            }
        }
        None
    });
    if fail {
        fs::write(root.join("fail-build"), "").unwrap();
    }
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &root);
    let mut submission = named_submission("build-pin", Some(&format!("FROM {old}\n")));
    submission.source.repository = None;
    coordinator.submit(&submission, 1002).unwrap();
    let runner =
        Arc::new(wrq_runner::Runner::new(root.join("attempts"), Default::default()).unwrap());
    let job = coordinator.state.jobs["build-pin"].clone();
    let locked = crate::image_fence::Fence::lock().unwrap();
    assert!(!coordinator.image_checks.allow(&job, &runner, &root, true));
    assert!(!coordinator.image_checks.probes.contains_key(&job.id));
    drop(locked);
    assert!(!coordinator.image_checks.allow(&job, &runner, &root, true));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("building").exists() {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    coordinator.cancel("build-pin", 1003).unwrap();
    crate::image_fence::intake(&coordinator, false).unwrap();
    let mut apply = Request::new("images-base-prune");
    apply.id = Some("prune".into());
    let refusal = crate::base_prune_tests::ask(&mut coordinator, &apply)
        .join()
        .unwrap();
    assert!(refusal
        .error
        .unwrap()
        .contains("settlement of local image builds"));
    assert!(!fake.calls().iter().any(|cmd| cmd.starts_with("image rm ")));
    if fail {
        let mut builds = Vec::new();
        super::check(&runner, &job, &job.id, &Default::default(), &mut builds).unwrap();
        assert_eq!(builds.len(), 1);
        fs::write(root.join("finish"), "").unwrap();
        super::settle_local_builds(&root.join("not-a-marker"), &builds);
        assert!(!builds[0].settlement_confirmed());
        let reply = crate::base_prune_tests::ask(&mut coordinator, &apply)
            .join()
            .unwrap();
        assert!(reply
            .error
            .unwrap()
            .contains("settlement of local image builds"));
    } else {
        fs::write(root.join("finish"), "").unwrap();
    }
    while !fail
        && fs::read_dir(&root).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("build-work-")
        })
    {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    if !fail {
        super::settle_local_builds(&root.join("not-a-marker"), &[]);
    }
    let images = fake.docker(&["image", "ls", "--quiet", "--no-trunc"]);
    assert_eq!(images.code, 0);
    for image in std::str::from_utf8(&images.stdout).unwrap().lines() {
        assert_eq!(fake.docker(&["image", "rm", "--force", image]).code, 0);
    }
}

#[test]
fn named_image_shares_build_failure_then_retries_and_runs_without_tools() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let root_clone = root.clone();
    fake.on_build_stream(move |_, args, emit| {
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root_clone.join("calls"))
            .unwrap();
        writeln!(file, "build").unwrap();
        emit("build started");
        emit("still building");
        if !root_clone.join("release").exists() {
            while !root_clone.join("release").exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            #[cfg(unix)]
            let status = {
                use std::os::unix::process::ExitStatusExt as _;
                std::process::ExitStatus::from_raw(1 << 8)
            };
            #[cfg(not(unix))]
            let status = std::process::ExitStatus::default();
            return Some(Ok(std::process::Output {
                status,
                stdout: Vec::new(),
                stderr: b"fetch of elan release failed\n".to_vec(),
            }));
        }
        while !root_clone.join("finish").exists() {
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        if let Some(context) = args.last() {
            let ctx = Path::new(context);
            for ignore in [
                ".dockerignore",
                ".containerignore",
                "Checker.Dockerfile.dockerignore",
            ] {
                if ctx.join(ignore).exists() {
                    return Some(Err(std::io::Error::other(format!(
                        "unfiltered upload control: {ignore}"
                    ))));
                }
            }
            if !(ctx.join("src/a").is_file() && ctx.join("src/b").is_file()) {
                return Some(Err(std::io::Error::other("missing context files")));
            }
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let service_stop = Arc::clone(&stop);
    let service_root = root.clone();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, "fixture").unwrap();
    let address = http.address();
    let service = thread::spawn(move || {
        crate::service::serve_inner_with_poll(
            &service_root,
            crate::store_tests::state().ledger.config().clone(),
            Default::default(),
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(60),
            &service_stop,
            None,
            Some(http),
            40,
            None,
            None,
            None,
        )
    });
    crate::service_tests::wait_recovered(&root);
    let missing = submit_named(&root, "missing-image-file", None);
    assert!(missing.error.unwrap().contains("Checker.Dockerfile"));
    let recipe = "FROM alpine:3.20\n";
    for id in ["checker-one", "checker-two"] {
        assert!(submit_named(&root, id, Some(recipe)).error.is_none());
        let job = await_job(&root, id, |job| {
            job.progress
                .as_ref()
                .and_then(|progress| progress.waiting_for.as_deref())
                .is_some_and(|reason| reason.starts_with("building image"))
        });
        assert_eq!(job.phase, Phase::Queued);
        assert!(job.admitted.is_none());
    }
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "build\n");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut cursor = 0;
    let mut build = Vec::new();
    while build.len() < 2 {
        let page = feed_wait(&root, "checker-one", cursor);
        assert_eq!(page.jobs[0].phase, Phase::Queued);
        cursor = page.cursor;
        build.extend(page.logs);
        assert!(Instant::now() < deadline, "live build output: {build:?}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(15));
    }
    assert_eq!(build.len(), 2);
    assert!(build.iter().all(|line| line.service == "build:"));
    assert_eq!(build[0].text, "build started");
    assert_eq!(build[1].text, "still building");
    assert!(feed_wait(&root, "checker-one", cursor).logs.is_empty());
    fs::write(root.join("release"), "").unwrap();
    // Resubmit as soon as the first waiter sees the failure; the second may still be probing it.
    let first = await_job(&root, "checker-one", |job| job.phase == Phase::Ended);
    assert!(
        matches!(first.outcome, Some(Outcome::Error(ref message)) if message.starts_with("image build failed:"))
    );
    fake.image("localhost/checker:current", &root);
    assert!(submit_named(&root, "checker-retry", Some(recipe))
        .error
        .is_none());
    let second = await_job(&root, "checker-two", |job| job.phase == Phase::Ended);
    assert_eq!(first.outcome, second.outcome);
    let failed = feed_wait(&root, "checker-one", cursor);
    assert_eq!(failed.logs.len(), 1);
    assert_eq!(failed.logs[0].text, "fetch of elan release failed");
    assert_eq!(failed.jobs[0].phase, Phase::Ended);
    for id in ["checker-one", "checker-two"] {
        // Older clients still receive the failure tail rather than the build-to-attempt feed.
        let mut wait = Request::new("wait");
        wait.id = Some(id.into());
        let reply = request(&root, &wait);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert!(reply.logs.iter().all(|line| line.service != "build:"));
        assert!(reply
            .logs
            .iter()
            .any(|line| line.text == "fetch of elan release failed"));
    }
    let mut seq = 0;
    for text in ["build started\n", "still building\n"] {
        let reply = replay_named(&address, &mut seq);
        assert_eq!(reply["phase"], "queued");
        assert_eq!(reply["service"], "build:");
        assert_eq!(reply["text"], text);
    }
    fs::write(root.join("finish"), "").unwrap();
    let retry = await_job(&root, "checker-retry", |job| job.phase == Phase::Ended);
    assert_eq!(
        retry.outcome,
        Some(Outcome::Passed),
        "{:?}",
        super::failure_page(&root, &retry, 0).unwrap()
    );
    let all = feed_wait(&root, "checker-retry", 0);
    let (build, attempt) = all.logs.split_at(all.logs.len() - 2);
    assert!(build.iter().all(|line| line.service == "build:"));
    assert_eq!(build[0].text, "build started");
    assert_eq!(build[1].text, "still building");
    assert!(
        build
            .iter()
            .any(|line| line.text.contains("could not publish base image alias")),
        "sequenced build log: {build:?}"
    );
    assert_eq!(attempt[0].text, "attempt-first");
    assert_eq!(attempt[1].text, "attempt-second");
    assert!(attempt.iter().all(|line| line.service == "job"));
    for line in &build[2..] {
        let reply = replay_named(&address, &mut seq);
        assert_eq!(reply["service"], line.service);
        assert_eq!(reply["text"], format!("{}\n", line.text));
        assert_eq!(seq, line.sequence + 1);
    }
    let attempt_reply = replay_named(&address, &mut seq);
    assert_eq!(attempt_reply["service"], "job");
    assert_eq!(attempt_reply["text"], "attempt-first\nattempt-second\n");
    assert_eq!(seq, attempt[1].sequence + 1);
    assert_eq!(attempt_reply["ended"], true);
    for (i, line) in all.logs.iter().enumerate() {
        let resumed = feed_wait(&root, "checker-retry", line.sequence);
        assert_eq!(resumed.logs, all.logs[i + 1..]);
        assert_eq!(resumed.cursor, all.cursor);
    }
    assert!(submit_named(&root, "checker-cached", Some(recipe))
        .error
        .is_none());
    assert_eq!(
        await_job(&root, "checker-cached", |job| job.phase == Phase::Ended).outcome,
        Some(Outcome::Passed)
    );
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "build\nbuild\n"
    );
    let source = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(source.path().join("Checker.Dockerfile"), recipe).unwrap();
    let declaration = JobFile::parse(&named_submission("tag", Some(recipe)).job_file).unwrap();
    let image = wrq_runner::BuildInputs::declared(source.path(), declaration.job("gate").unwrap())
        .unwrap()
        .unwrap()
        .image("test");
    let inspection = fake.docker(&["image", "inspect", &image]);
    assert_eq!(inspection.code, 0);
    let labels = String::from_utf8(inspection.stdout).unwrap();
    for label in [
        "wrq.managed",
        "job-base-image",
        "wrq.pin",
        image.split_once(':').unwrap().1,
    ] {
        assert!(labels.contains(label), "{label}: {labels}");
    }
    assert!(retry
        .image_build_warning
        .unwrap()
        .contains("no recorded project"));
    let alias = "localhost/checker:current";
    stop.store(true, Ordering::Relaxed);
    service.join().unwrap().unwrap();
    assert_eq!(fake.docker(&["image", "rm", &alias]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", &image]).code, 0);
    assert_eq!(
        fake.docker(&["volume", "rm", "wrq-base-image-alias-publisher"])
            .code,
        0
    );
}

#[test]
fn a_workflow_naming_the_alias_runs_the_newly_built_version() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let builds = wrq_runner::Builds::new(dir.path(), "runner", 16 * 1024);
    let second = wrq_runner::Builds::new(&dir.path().join("second"), "second", 16 * 1024);
    let reopened = wrq_runner::Builds::new(dir.path(), "runner", 16 * 1024);
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let name = "a".repeat(245);
    let declaration = named_submission("alias", None)
        .job_file
        .replace("'checker'", &format!("'{name}'"))
        .replace("[images.checker]", &format!("[images.{name}]"));
    let file = JobFile::parse(&declaration).unwrap();
    let alias = &format!("localhost/{name}:current");
    let inspect = |name: &str| {
        let result = fake.docker(&["image", "inspect", name]);
        assert_eq!(result.code, 0, "{name}");
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()[0]["Id"].clone()
    };
    fake.image(alias, &tree);
    let manual = inspect(alias);
    let mut versions: Vec<String> = Vec::new();
    for (index, (base, project)) in [
        ("3.18", "forge.example/team-a/checker"),
        ("3.19", "forge.example/team-a/checker"),
        ("3.20", "forge.example/team-a/checker"),
        ("3.21", "forge.example/team-b/checker"),
        ("3.22", "forge.example/team-a/checker"),
        ("3.23", "forge.example/team-a/checker"),
    ]
    .into_iter()
    .enumerate()
    {
        let recipe = tree.join("Checker.Dockerfile");
        fs::write(&recipe, format!("FROM alpine:{base}\n")).unwrap();
        let mut inputs = wrq_runner::BuildInputs::declared(&tree, file.job("gate").unwrap())
            .unwrap()
            .unwrap();
        inputs.set_alias_project(project);
        if index == 4 {
            let root = tree.to_str().unwrap();
            fs::copy(&recipe, tree.join("Dockerfile")).unwrap();
            let args = [
                "build",
                "--tag",
                alias,
                "--label",
                "wrq.managed=true",
                "--",
                root,
            ];
            assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
            assert_eq!(fake.docker(&args).code, 0);
        }
        let before = (index >= 4).then(|| inspect(alias));
        let publisher = match index {
            2 => &reopened,
            5 => &second,
            _ => &builds,
        };
        let held = (index == 2).then(|| {
            let lock = fs::File::open(dir.path().join("alias-publisher.lock")).unwrap();
            lock.lock().unwrap();
            lock
        });
        let build = publisher
            .request(&inputs, &wrq_core::BuildQuota::default())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        if held.is_some() {
            while fake
                .docker(&["image", "inspect", &inputs.image("test")])
                .code
                != 0
            {
                assert!(Instant::now() < deadline);
            }
            assert!(build.result().is_none());
            assert_eq!(inspect(alias), inspect(&versions[1]));
            drop(held);
        }
        loop {
            if let Some(result) = build.result() {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        let version = inputs.image("test");
        let log = publisher.log(&inputs).unwrap();
        match index {
            0 => {
                assert_eq!(inspect(alias), manual, "manual alias must not move");
                assert!(log.contains("no recorded project"), "{log}");
                assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
            }
            1 | 2 => {
                assert_eq!(inspect(alias), inspect(&version));
                let reply = fake.docker(&["image", "inspect", alias]);
                let inspected: serde_json::Value = serde_json::from_slice(&reply.stdout).unwrap();
                assert_eq!(
                    inspected[0]["Config"]["Labels"]["wrq.alias.project"],
                    "forge.example/team-a/checker"
                );
                assert!(!log.contains("could not publish"), "{log}");
            }
            3 => {
                assert_eq!(inspect(alias), inspect(&versions[2]));
                assert!(
                    log.contains("belongs to \"forge.example/team-a/checker\""),
                    "{log}"
                );
                assert_workflow_uses_alias(&fake, &tree, alias, &inspect(&versions[2]));
            }
            4 => {
                assert_eq!(inspect(alias), before.unwrap());
                assert!(log.contains("no recorded project"), "{log}");
                assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
                assert_eq!(fake.docker(&["tag", &versions[2], alias]).code, 0);
            }
            _ => {
                assert_eq!(inspect(alias), before.unwrap());
                assert!(
                    log.contains("one alias-publishing runner per Docker engine"),
                    "{log}"
                );
                assert!(
                    log.contains("docker volume rm wrq-base-image-alias-publisher"),
                    "{log}"
                );
            }
        }
        assert_eq!(fake.docker(&["image", "inspect", &version]).code, 0);
        versions.push(version);
    }
    assert!(!fake.calls().iter().any(|call| call.starts_with("create ")));
    assert_eq!(fake.docker(&["image", "rm", alias]).code, 0);
    assert_eq!(
        fake.docker(&["volume", "rm", "wrq-base-image-alias-publisher"])
            .code,
        0
    );
    for version in versions {
        assert_eq!(fake.docker(&["image", "rm", &version]).code, 0);
    }
}

fn assert_workflow_uses_alias(
    fake: &wrq_runner::MockEngine,
    tree: &Path,
    alias: &str,
    expected: &serde_json::Value,
) {
    // Model the workflow's job container: resolve the alias before running its command.
    let compose = tree.join("workflow.yml");
    fs::write(
        &compose,
        format!("services: {{job: {{image: '{alias}', command: ['true']}}}}\n"),
    )
    .unwrap();
    let path = compose.to_str().unwrap();
    let call = |args: &[&str]| {
        let prefix = ["compose", "--project-name", "workflow", "--file", path];
        fake.docker(&[prefix.as_slice(), args].concat())
    };
    for action in ["create", "start"] {
        assert_eq!(call(&[action, "job"]).code, 0, "{action}");
    }
    let result = fake.docker(&["container", "inspect", "workflow-job-1"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let workflow: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(&workflow[0]["Image"], expected);
    assert_eq!(workflow[0]["State"]["ExitCode"], 0);
    assert_eq!(call(&["down"]).code, 0);
}

#[test]
fn unpinned_image_checks_fallback_across_hosts_and_release_per_host() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_path_buf(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
    submission.lease = None;
    submission.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());

    // Job becomes ready on host "1" with a distinct prepared image tag, without pinning.
    let mut ready_1 = wrq_runner::PreparedImages::default();
    ready_1.keys.insert("job".into(), "key-on-1".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("1".into())), ready_1);
    assert!(coordinator.image_checks.has_prepared_images_on(&id, "1"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "0"));
    assert_eq!(
        coordinator
            .state
            .pool
            .as_ref()
            .unwrap()
            .pinned_host(&job_id),
        None
    );

    // Host "0" sees admission_on == None (needs probe on "0"), while host "1" sees Some(true).
    let job = coordinator.state.jobs.get(&id).unwrap().clone();
    assert_eq!(
        coordinator.image_checks.admission_on(&job, Some("1")),
        Some(true)
    );
    assert_eq!(coordinator.image_checks.admission_on(&job, Some("0")), None);

    // Releasing an active probe on host "0" preserves ready images on healthy host "1".
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("0"), move || {
        std::thread::spawn(move || {
            let _ = rx.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    assert_eq!(
        coordinator.image_checks.admission_on(&job, Some("0")),
        Some(false)
    );
    assert_eq!(coordinator.image_checks.release_host("0"), vec![id.clone()]);
    assert!(coordinator.image_checks.has_prepared_images_on(&id, "1"));
    let _ = tx.send(());

    // Active probe on host "0" is released when host "0"'s accept policy excludes the job.
    let (tx2, rx2) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("0"), move || {
        std::thread::spawn(move || {
            let _ = rx2.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (1 s)".into()),
        ..Default::default()
    });
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .accept = Some(wrq_core::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    let pool = coordinator.state.pool.as_ref().unwrap();
    let ineligible = coordinator
        .image_checks
        .release_ineligible_probes(|jid, host| {
            pool.host_accepts_waiting(host, &wrq_core::JobId::new(jid))
        });
    assert_eq!(ineligible, vec![id.clone()]);
    let _ = tx2.send(());

    // drain_host clears job.progress for jobs actively probing on the drained host.
    let (tx3, rx3) = std::sync::mpsc::channel::<()>();
    coordinator.image_checks.track_on(&job, Some("1"), move || {
        std::thread::spawn(move || {
            let _ = rx3.recv();
            Ok((Check::Absent, Vec::new(), None))
        })
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (2 s)".into()),
        ..Default::default()
    });
    coordinator.start_drain_host(None, "1").unwrap();
    assert!(coordinator.state.jobs[&id].progress.is_none());
    let _ = tx3.send(());

    // Admitting on host "0" takes host "0"'s PreparedImages and cleans up host "1"'s entry.
    let mut ready_0 = wrq_runner::PreparedImages::default();
    ready_0.keys.insert("job".into(), "key-on-0".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("0".into())), ready_0);
    let mut ready_1_again = wrq_runner::PreparedImages::default();
    ready_1_again.keys.insert("job".into(), "key-on-1".into());
    coordinator
        .image_checks
        .ready
        .insert((id.clone(), Some("1".into())), ready_1_again);
    let taken = coordinator
        .image_checks
        .take_on(&id, Some("0"))
        .expect("prepared images for host 0");
    assert_eq!(taken.keys.get("job").map(String::as_str), Some("key-on-0"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "0"));
    assert!(!coordinator.image_checks.has_prepared_images_on(&id, "1"));
}

#[test]
fn refresh_images_clears_legacy_direct_container_pins_and_progress() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_path_buf(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
    submission.lease = None;
    let id = submission.id.clone();
    let job_id = wrq_core::JobId::new(&id);
    request.submission = Some(submission);
    assert!(coordinator.handle(&request, 0).unwrap().error.is_none());

    // Replace the pool queue entry with a legacy direct-container pin and stale build progress.
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.withdraw(&job_id));
    pool.submit(wrq_core::PoolJob {
        request: wrq_core::JobRequest {
            id: job_id.clone(),
            kind: wrq_core::JobKind::Container,
            size: None,
            cpus: Some(1),
            memory_mib: Some(512),
            priority: None,
        },
        name: Some("test".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: std::collections::BTreeSet::new(),
        pinned: Some("0".into()),
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    })
    .unwrap();
    assert_eq!(pool.pinned_host(&job_id), Some("0"));
    // Hold the queue so tick runs refresh_images without needing a remote runner to start the job.
    pool.hold_queue(wrq_core::QueueHold {
        reason: "test".into(),
        since_ms: 0,
    });
    coordinator.state.jobs.get_mut(&id).unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image (1 s)".into()),
        ..Default::default()
    });
    let remotes = std::collections::BTreeMap::new();
    let mut tasks = std::collections::BTreeMap::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
    assert_eq!(
        coordinator
            .state
            .pool
            .as_ref()
            .unwrap()
            .pinned_host(&job_id),
        None
    );
    assert!(coordinator.state.jobs[&id].progress.is_none());
}
