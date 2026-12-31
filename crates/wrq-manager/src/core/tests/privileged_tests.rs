use crate::{Manager, Request, SqliteStore};

// r[verify jobs.privilege-selectors]
#[test]
fn privileged_submission_refuses_interpolated_inheritance_even_with_a_literal_decoy() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config.clone(),
        100,
    )
    .unwrap();
    for (declared, allowed) in [(false, false), (true, false), (false, true), (true, true)] {
        config.allow_privileged = allowed;
        coordinator.state.ledger.reload(config.clone());
        let mut submission = crate::manager_tests::submission();
        submission.job_file.push_str("\nenv={BASE='actual'}\n");
        if declared {
            submission.job_file.push_str("privileged=true\n");
        }
        submission.archive = crate::archive_tests::archive_files(&[
            (
                "compose.yml",
                "services: {job: {extends: {file: '${BASE}.yml', service: base}}}\n",
            ),
            (
                "${BASE}.yml",
                "services: {base: {image: alpine:3.20, privileged: false}}\n",
            ),
            (
                "actual.yml",
                "services: {base: {image: alpine:3.20, privileged: true}}\n",
            ),
        ]);
        let mut request = Request::new("submit");
        request.submission = Some(submission);
        let error = coordinator.handle(&request, 0).unwrap_err().to_string();
        assert!(error.contains("`extends` of service `job`"), "{error}");
        assert!(error.contains("interpolation is not supported"), "{error}");
        assert!(coordinator.state.jobs.is_empty());
        assert_eq!(coordinator.state.ledger.waiting_ids(), []);
    }
}

// r[verify jobs.privilege-consent]
// r[verify jobs.privilege-record]
#[test]
fn privileged_submission_requires_both_service_declaration_and_host_permission() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config.clone(),
        100,
    )
    .unwrap();
    let seed = coordinator.state.clone();
    for sidecar in [false, true] {
        for (declared, allowed, missing) in [
            (false, false, "job-file declaration and host switch"),
            (false, true, "job-file declaration"),
            (true, false, "host switch"),
            (true, true, ""),
        ] {
            config.allow_privileged = allowed;
            coordinator.state = seed.clone();
            coordinator.state.ledger.reload(config.clone());
            let mut submission = crate::manager_tests::submission();
            let (service, compose) = if sidecar {
                submission
                    .job_file
                    .push_str("\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n");
                ("db", "services:\n  job: {depends_on: [db]}\n  db: {extends: {file: base.yml, service: base}}\n")
            } else {
                (
                    "job",
                    "services:\n  job: {extends: {file: base.yml, service: base}}\n",
                )
            };
            if declared {
                submission.job_file.push_str("\nprivileged=true\n");
            }
            submission.archive = crate::archive_tests::archive_files(&[
                ("compose.yml", compose),
                ("base.yml", "services:\n  base: {privileged: true}\n"),
            ]);
            let mut request = Request::new("submit");
            request.submission = Some(submission);
            if missing.is_empty() {
                let reply = coordinator.handle(&request, 0).unwrap();
                assert_eq!(reply.jobs[0].privileged_services, [service]);
                let reply = coordinator.handle(&Request::new("status"), 1).unwrap();
                assert_eq!(
                    serde_json::to_value(&reply.jobs[0]).unwrap()["privileged_services"],
                    serde_json::json!([service])
                );
                assert_eq!(reply.jobs[0].job_file, "");
                let mut reopened = Manager::open(
                    SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
                    dir.path().into(),
                    config.clone(),
                    100,
                )
                .unwrap();
                assert_eq!(
                    reopened.handle(&Request::new("status"), 1).unwrap().jobs[0]
                        .privileged_services,
                    [service]
                );
            } else {
                let error = coordinator.handle(&request, 0).unwrap_err().to_string();
                assert_eq!(error, format!("service `{service}` is privileged: missing {missing}; requires `privileged = true` for this service and host `allow_privileged = true`"));
                assert!(coordinator.state.jobs.is_empty());
                assert_eq!(coordinator.state.ledger.waiting_ids(), []);
            }
        }
    }
}

// r[verify jobs.privilege-consent]
#[test]
fn unstarted_privileged_services_do_not_require_permission() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        100,
    )
    .unwrap();
    let mut submission = crate::manager_tests::submission();
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services:\n  job: {}\n  other: {privileged: true}\n",
    )]);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    assert_eq!(
        coordinator.handle(&request, 0).unwrap().jobs[0].privileged_services,
        [] as [String; 0]
    );
}

#[test]
fn privileged_consent_is_specific_and_compose_files_stay_in_the_job_tree() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = crate::store_tests::state().ledger.config().clone();
    config.allow_privileged = true;
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut submission = crate::manager_tests::submission();
    submission
        .job_file
        .push_str("\nprivileged=true\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n");
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services:\n  job: {depends_on: [db]}\n  db: {privileged: true}\n",
    )]);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    assert!(coordinator
        .handle(&request, 0)
        .unwrap_err()
        .to_string()
        .contains("service `db` is privileged: missing job-file declaration"));
    for compose in [
        "services:\n  job: {extends: {file: /outside.yml, service: base}}\n",
        "services:\n  job: {extends: {file: ../outside.yml, service: base}}\n",
    ] {
        request.submission.as_mut().unwrap().archive =
            crate::archive_tests::archive_files(&[("compose.yml", compose)]);
        let error = coordinator.handle(&request, 0).unwrap_err().to_string();
        assert!(error.contains("outside the job tree"), "{error}");
    }
    assert!(coordinator.state.jobs.is_empty());
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
}
