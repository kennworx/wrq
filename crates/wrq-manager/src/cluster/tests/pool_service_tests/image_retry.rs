#[test]
fn pool_named_image_waiter_keeps_its_failed_generation_across_a_miss() {
    use crate::image_admission::{self, Check};
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use wrq_runner::{BuildFailure, BuildProgress, Outcome, PreparedImages};

    #[derive(Default)]
    struct Probe(Mutex<usize>);
    impl RunnerClient for Probe {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            let mut reply = RunnerReply {
                host: Some("0".into()),
                ..Default::default()
            };
            if request.verb != "runner-image-check" {
                return Ok(reply);
            }
            let mut polls = self.0.lock().unwrap();
            let prepared = |generation| -> PreparedImages {
                serde_json::from_value(serde_json::json!({
                    "project":"wrq-checker", "keys":{"job":"v1"},
                    "base":{"service":"job","image":"localhost/checker:v1","generation":generation}
                }))
                .unwrap()
            };
            let waiting = |generation| {
                Check::Building(
                    prepared(generation),
                    BuildProgress {
                        elapsed: Duration::ZERO,
                        idle: Duration::ZERO,
                        process_running: true,
                    },
                )
            };
            reply.image_check = Some(if request.id == "new-checker" {
                assert_eq!(request.images.is_none(), request.archive.is_some());
                waiting(2)
            } else {
                *polls += 1;
                if *polls == 1 {
                    assert!(request.archive.is_some());
                    waiting(1)
                } else if *polls == 2 {
                    assert!(request.images.is_some());
                    anyhow::bail!("lost readiness reply");
                } else if request.images.as_ref().is_some_and(|images| {
                    serde_json::to_value(images).unwrap()["base"]["generation"] == 1
                }) && request.archive.is_none()
                {
                    Check::Failed(BuildFailure {
                        message: "image build failed: transient fetch".into(),
                        tail: vec!["transient fetch".into()],
                    })
                } else {
                    waiting(2)
                }
            });
            Ok(reply)
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let submit = |coordinator: &mut crate::Manager<_>, id| {
        let mut request = crate::Request::new("submit");
        let mut submission = crate::fixtures::container_submission(id).unwrap();
        submission.lease = None;
        submission
            .job_file
            .push_str("\nimage='checker'\n[images.checker]\ndockerfile='Dockerfile'\n");
        submission.archive = crate::archive_tests::archive_files(&[
            ("compose.yml", "services: {job: {image: alpine}}"),
            ("Dockerfile", "FROM alpine\n"),
        ]);
        request.submission = Some(submission);
        assert!(coordinator.handle(&request, 0).unwrap().error.is_none());
    };
    let probe = Arc::new(Probe::default());
    let remotes: Runners = BTreeMap::from([("0".into(), Arc::clone(&probe) as _)]);
    let mut tasks = BTreeMap::new();
    submit(&mut coordinator, "old-checker");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut submitted = false;
    loop {
        if *probe.0.lock().unwrap() >= 2 && !submitted {
            submit(&mut coordinator, "new-checker");
            submitted = true;
        }
        crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 1).unwrap();
        let old = &coordinator.state.jobs["old-checker"];
        if let Some(outcome) = &old.outcome {
            assert_eq!(
                outcome,
                &Outcome::Error("image build failed: transient fetch".into())
            );
            assert_eq!(
                image_admission::failure_page(root.path(), old, 0)
                    .unwrap()
                    .lines[0]
                    .text,
                "transient fetch"
            );
            assert!(coordinator.state.jobs["new-checker"].outcome.is_none());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "old waiter did not receive its generation's failure"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}
