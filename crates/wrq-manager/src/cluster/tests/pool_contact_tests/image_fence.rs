#[test]
fn image_fence_pool_requires_deferred_opaque_intake() {
    struct NoFenceRpc;
    impl RunnerClient for NoFenceRpc {
        fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
            panic!("unexpected runner call: {}", request.verb)
        }
    }
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("other-host"));
    rig.step(1);
    assert_eq!(
        rig.coordinator.state.jobs["other-host"].host.as_deref(),
        Some("0")
    );
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    for host in ["0", "1"] {
        rig.coordinator
            .runners
            .insert(host.into(), Arc::new(NoFenceRpc));
    }
    let error = rig
        .coordinator
        .submit(&crate::fixtures::container_submission("late").unwrap(), 0)
        .unwrap_err();
    assert!(format!("{error:#}").contains("pool image intake requires a reservation"));
    assert!(!rig.coordinator.state.jobs.contains_key("late"));
    let mut clear = crate::Request::new(crate::base_prune::CLEAR_INTAKE_REQUEST);
    clear.host = Some("1".into());
    clear.id = Some("pool-token".into());
    let error = crate::base_prune_tests::ask(&mut rig.coordinator, &clear)
        .join()
        .unwrap()
        .error
        .unwrap();
    assert!(error.contains("other-host") && error.contains("across the pool"));
    rig.coordinator.save_when_due(true, 2).unwrap();
}

#[test]
fn base_image_prune_pool_lost_report_keeps_only_its_batch_fenced() {
    use crate::base_prune::{runner_operation, ACK, APPLY, CLEAR, SELECT};
    struct Pruner(Mutex<Vec<(String, String)>>);
    impl RunnerClient for Pruner {
        fn call(&self, op: &RunnerRequest) -> Result<RunnerReply> {
            assert_eq!(op.expected_host.as_deref(), Some("1"));
            self.0
                .lock()
                .unwrap()
                .push((op.verb.clone(), op.id.clone()));
            let mut reply = if op.verb == SELECT {
                RunnerReply {
                    image_ids: (if op.image_ids.is_empty() { 0..4 } else { 4..6 })
                        .map(|i| format!("localhost/checker:v{i}"))
                        .collect(),
                    ..RunnerReply::default()
                }
            } else {
                assert!(matches!(op.verb.as_str(), APPLY | ACK | CLEAR));
                if op.verb != CLEAR {
                    let range = if op.after == 1 { 0..4 } else { 4..6 };
                    assert_eq!(op.id, format!("prune-{}", op.after));
                    assert_eq!(
                        op.image_ids,
                        range
                            .map(|i| format!("localhost/checker:v{i}"))
                            .collect::<Vec<_>>()
                    );
                }
                let result = runner_operation(op, 0, &[])?;
                if op.verb == APPLY && op.after == 2 {
                    bail!("lost runner report");
                }
                result
            };
            reply.host = Some("1".into());
            Ok(reply)
        }
    }
    let _docker = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    let fresh = tempfile::tempdir_in("../../tmp").unwrap();
    let original = crate::fixtures::basic(fresh.path()).unwrap();
    let config = original.state.ledger.config().clone();
    drop(original);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    let runner = Arc::new(Pruner(Mutex::new(Vec::new())));
    rig.coordinator.runners.insert("1".into(), runner.clone());
    let mut request = crate::Request::new("images-base-prune");
    request.host = Some("1".into());
    request.id = Some("prune".into());
    let partial = crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap();
    assert_ne!(partial.code, 0);
    let report = partial.image_plan.unwrap();
    assert!(report.text.contains("skipped localhost/checker:v0"));
    assert!(!report.text.contains("skipped localhost/checker:v4"));
    let error = partial.error.unwrap();
    assert!(
        error.contains("prune-2") && error.contains("lost runner report"),
        "{error}"
    );
    assert_eq!(
        runner
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(verb, _)| verb.as_str())
            .collect::<Vec<_>>(),
        [SELECT, APPLY, ACK, SELECT, APPLY]
    );
    let db = rusqlite::Connection::open(engine.path().join("image-fence.sqlite")).unwrap();
    for (id, state) in [("prune-1", "released"), ("prune-2", "ambiguous")] {
        let saved: String = db
            .query_row("SELECT state FROM prune_batch WHERE id=?1", [id], |row| row.get(0))
            .unwrap();
        assert_eq!(saved, state);
    }
    let mut restarted = crate::Manager::open(
        crate::SqliteStore::open(&fresh.path().join("state.sqlite")).unwrap(),
        fresh.path().to_owned(),
        config,
        120_000,
    )
    .unwrap();
    let pin = crate::fixtures::container_submission("late-pin").unwrap();
    assert!(restarted
        .submit(&pin, 1)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    request.verb = "images-base-clear".into();
    request.id = Some("prune-2".into());
    assert!(crate::base_prune_tests::ask(&mut rig.coordinator, &request)
        .join()
        .unwrap()
        .image_plan
        .is_some());
    restarted.submit(&pin, 2).unwrap();
}

#[test]
fn pool_image_runner_errors_name_the_host_and_report_unsupported() {
    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64", "linux/arm64"]);
    for (old, expected) in [(false, "connection lost"), (true, "unsupported")] {
        rig.coordinator.runners.insert(
            "1".into(),
            Arc::new(ImagesFake {
                host: "1",
                fail: !old,
                old,
            }),
        );
        for verb in ["images-plan", "images-inventory"] {
            let mut request = crate::Request::new(verb);
            request.host = Some("1".into());
            let error = rig.coordinator.handle(&request, 0).unwrap_err().to_string();
            assert!(error.contains('1') && error.contains(expected), "{error}");
        }
    }
}
