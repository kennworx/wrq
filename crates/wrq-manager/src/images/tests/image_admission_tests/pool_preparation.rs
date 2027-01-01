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

// r[verify cluster.placement-inputs]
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
    let mut coordinator = crate::Manager::open_pool(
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
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_selected(|_, _| false).is_none());
    coordinator.state.jobs.get_mut(id).unwrap().host = Some("0".into());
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
        crate::pool_image_fence::seed_binding(&root, id, &[("0", "epoch")], false);
        coordinator.pool_fence = crate::pool_image_fence::PoolFence::load(&root).unwrap();
    }
    if reply_fault == Some("prior-acceptance") {
        remote
            .runner
            .retention_store()
            .unwrap()
            .number_start(id)
            .unwrap();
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
            crate::image_fence::Fence::lock()
                .unwrap()
                .db
                .execute("DELETE FROM pool_reservation WHERE token='epoch'", [])
                .unwrap();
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
            assert_eq!(saved.jobs[id].host.as_deref(), Some("0"));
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
