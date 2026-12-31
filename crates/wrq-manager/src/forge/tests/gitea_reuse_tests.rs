use super::{
    bootstrap, gitea_host_toml, gitea_launch, registration, serve_http_sequence, write_token,
    Gitea, HostConfig, Manager, Outcome, Phase, SqliteStore, Store, TcpListener, WaitingJob,
};
use crate::Job;
use serde_json::{json, Value};

type Reply = (&'static str, String);

fn jobs(count: u64) -> (tempfile::TempDir, TcpListener, Vec<Job>) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let host = HostConfig::parse(&gitea_host_toml(&url, &token)).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut manager = Manager::open(store, dir.path().to_path_buf(), host, 30_000).unwrap();
    let waiting: Vec<_> = (1..=count)
        .map(|id| {
            let job = WaitingJob {
                handle: id.to_string(),
                labels: vec!["wrq-ci".into(), "cpu-2".into()],
                repo_id: 1,
                run_id: 100 + id,
                name: "gate".into(),
                head_sha: Some("a".repeat(40)),
                metadata: None,
            };
            ("org/repo".to_owned(), job)
        })
        .collect();
    manager
        .apply_named_ci_poll::<Gitea>(
            Some("gitea"),
            &waiting,
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let saved = manager.store.load().unwrap().unwrap();
    let mut jobs: Vec<_> = saved.jobs.values().cloned().collect();
    jobs.sort_unstable_by_key(|job| job.gitea_ci.as_ref().unwrap().job_id);
    (dir, listener, jobs)
}

fn ok(body: &Value) -> Reply {
    ("200 OK", body.to_string())
}

fn runner(receipt: &registration::Receipt) -> Value {
    json!({
        "id": receipt.runner_id, "name": receipt.name, "status": "offline",
        "busy": false, "disabled": false, "ephemeral": false, "runner_group_id": 0,
        "labels": [{"id": 0, "name": "cpu-2", "type": "custom"},
                   {"id": 1, "name": "wrq-ci", "type": "custom"}],
    })
}

fn queue(job: &Job) -> [Reply; 2] {
    let ci = job.gitea_ci.as_ref().unwrap();
    [
        ok(&json!({"total_count": 1, "jobs": [{
            "id": ci.job_id, "run_id": ci.run_id, "name": "gate", "head_sha": "a".repeat(40),
            "labels": ci.labels,
            "url": format!("{}/repos/{}/actions/jobs/{}", ci.api_url, ci.repository, ci.job_id),
        }]})),
        ok(&json!({"total_count": 0, "jobs": []})),
    ]
}

fn prepare(
    listener: &TcpListener,
    job: &mut Job,
    validation: Vec<Reply>,
    create: Option<u64>,
) -> registration::Receipt {
    let [queued, pending] = queue(job);
    let mut replies = vec![queued.clone(), pending];
    replies.extend(validation);
    replies.push(queued);
    if let Some(id) = create {
        replies.push(ok(&json!({"token": "repository-token"})));
        replies.push(ok(&json!({"runner": {
            "id": id.to_string(), "name": "$runner_name", "uuid": format!("uuid-{id}"),
            "token": format!("runner-secret-{id}"), "ephemeral": false,
            "labels": job.gitea_ci.as_ref().unwrap().labels,
        }})));
    }
    let server = serve_http_sequence(listener.try_clone().unwrap(), replies);
    bootstrap::prepare(job).unwrap();
    let requests = server.join().unwrap();
    assert!(requests.iter().all(|r| !r.starts_with("DELETE ")));
    let receipt = registration::receipt(job).unwrap();
    let ci = job.gitea_ci.as_ref().unwrap();
    if let Some(id) = create {
        assert_eq!(receipt.runner_id, id);
        let token = &requests[requests.len() - 2];
        assert!(token.starts_with(&format!(
            "POST /api/v1/repos/{}/actions/runners/registration-token ",
            ci.repository
        )));
    } else {
        assert!(requests.iter().all(|r| r.starts_with("GET ")));
        assert!(requests[2].starts_with(&format!(
            "GET /api/v1/repos/{}/actions/runners/{} ",
            ci.repository, receipt.runner_id
        )));
    }
    let file: Value = serde_json::from_slice(&ci.bootstrap.as_ref().unwrap().0).unwrap();
    assert_eq!(file["name"], receipt.name);
    assert_eq!(
        file["token"],
        format!("runner-secret-{}", receipt.runner_id)
    );
    assert!(!serde_json::to_string(job)
        .unwrap()
        .contains("runner-secret"));
    receipt
}

#[test]
fn ephemeral_receipt_failure_never_hands_out_a_credential_even_if_cleanup_fails() {
    use std::{fs, thread, time::Duration};
    use wrq_runner::test_http::{Response, Server};

    let (_root, listener, mut jobs) = jobs(1);
    let job = &mut jobs[0];
    job.gitea_ci.as_mut().unwrap().config.reuse_registration = false;
    let [queued, pending] = queue(job);
    let path = bootstrap::path(job);
    let server = Server::from_listener(listener).unwrap();
    let result = thread::scope(|scope| {
        let start = scope.spawn(|| bootstrap::prepare(job));
        let next = || {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        for (_, body) in [
            queued.clone(),
            pending,
            queued,
            ok(&json!({"token":"repository-token"})),
        ] {
            next().respond(Response::from_string(body)).unwrap();
        }
        let mut register = next();
        let data: Value = serde_json::from_reader(register.as_reader()).unwrap();
        assert_eq!(data["ephemeral"], true);
        // Lose the reserved receipt after registration but before publishing its ID.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let reply = json!({"runner":{"id":"65","name":data["name"],"uuid":"uuid-65",
            "token":"private-runner-token","ephemeral":true,"labels":data["labels"]}});
        register
            .respond(Response::from_string(reply.to_string()))
            .unwrap();
        let cleanup = next();
        assert_eq!(cleanup.method().as_str(), "GET");
        assert_eq!(cleanup.url(), "/api/v1/repos/org/repo/actions/runners/65");
        cleanup.respond(Response::empty(503)).unwrap();
        start.join().unwrap()
    });
    let error = result.unwrap_err();
    assert!(!format!("{error:#}").contains("private-runner-token"));
    assert!(job.gitea_ci.as_ref().unwrap().bootstrap.is_none());
    assert!(server.try_recv().unwrap().is_none());
}

fn settle(job: &Job, cleaned: bool) -> Outcome {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.phase = Phase::Ended;
    attempt.cleaned = cleaned;
    attempt.outcome = Some(Outcome::Passed);
    gitea_launch::read_outcome(job, attempt)
        .join()
        .unwrap()
        .unwrap()
        .outcome
        .unwrap()
}

// r[verify ci.gitea-registration]
// r[verify ci.gitea-result]
#[test]
fn gitea_reuses_only_after_exact_terminal_claim_and_cleanup() {
    let (_dir, listener, mut jobs) = jobs(4);
    let original = jobs[0].clone();
    let first = prepare(&listener, &mut jobs[0], vec![], Some(21));
    let result = |run, name: &str| {
        ok(
            &json!({"id": 1, "run_id": run, "runner_id": 21, "runner_name": name,
                  "status": "completed", "conclusion": "failure"}),
        )
    };
    let server = serve_http_sequence(
        listener.try_clone().unwrap(),
        vec![result(102, &first.name), result(101, "unrelated")],
    );
    // Settlement uses the saved job and durable receipt, never the transient bootstrap.
    assert_eq!(settle(&original, false), Outcome::Passed);
    for _ in 0..2 {
        assert!(matches!(settle(&original, true), Outcome::Error(_)));
    }
    let requests = server.join().unwrap();
    assert!(requests
        .iter()
        .all(|r| r.starts_with("GET /api/v1/repos/org/repo/actions/jobs/1 ")));
    gitea_launch::cleanup_failed_start(&original);
    let concurrent = prepare(&listener, &mut jobs[1], vec![], Some(22));
    assert_ne!(first.name, concurrent.name);

    let confirm = || {
        let server = serve_http_sequence(
            listener.try_clone().unwrap(),
            vec![result(101, &first.name)],
        );
        assert_eq!(settle(&original, true), Outcome::Failed(1));
        server.join().unwrap();
    };
    confirm();
    jobs[2].gitea_ci.as_mut().unwrap().labels.reverse();
    let reused = prepare(&listener, &mut jobs[2], vec![ok(&runner(&first))], None);
    assert_eq!(reused.runner_id, first.runner_id);
    assert_eq!(reused.name, first.name);
    // A replay of the earlier settlement cannot release the current attempt's identity.
    confirm();
    prepare(&listener, &mut jobs[3], vec![], Some(23));
}

// r[verify ci.gitea-registration]
#[test]
fn gitea_unavailable_or_ambiguous_checks_preserve_the_registration() {
    let (_dir, listener, mut jobs) = jobs(7);
    let first = prepare(&listener, &mut jobs[0], vec![], Some(31));
    bootstrap::failed_start(&jobs[0]);
    let mut wrong_id = runner(&first);
    wrong_id["id"] = json!(999);
    let mut incomplete = runner(&first);
    incomplete["busy"] = json!("private-response-data");
    for (job, validation) in jobs[1..5].iter_mut().zip([
        vec![("503 Unavailable", "private-response-data".into())],
        vec![ok(&wrong_id)],
        vec![ok(&incomplete)],
        vec![
            ("404 Not Found", String::new()),
            ("403 Forbidden", String::new()),
        ],
    ]) {
        let mut replies = queue(job).to_vec();
        replies.extend(validation);
        let server = serve_http_sequence(listener.try_clone().unwrap(), replies);
        let err = bootstrap::prepare(job).unwrap_err();
        assert!(!format!("{err:#}").contains("private-response-data"));
        assert!(job.gitea_ci.as_ref().unwrap().bootstrap.is_none());
        assert!(registration::receipt(job).is_none());
        assert!(server.join().unwrap().iter().all(|r| r.starts_with("GET ")));
    }
    let mut busy = runner(&first);
    busy["busy"] = json!(true);
    busy["status"] = json!("online");
    prepare(&listener, &mut jobs[5], vec![ok(&busy)], Some(32));
    let reused = prepare(&listener, &mut jobs[6], vec![ok(&runner(&first))], None);
    assert_eq!(reused.runner_id, first.runner_id);
}

// r[verify ci.gitea-registration]
#[test]
fn gitea_replaces_removed_or_changed_registrations_without_deleting_them() {
    let (_dir, listener, mut jobs) = jobs(7);
    let mut current = prepare(&listener, &mut jobs[0], vec![], Some(41));
    bootstrap::failed_start(&jobs[0]);
    for (job, (key, value)) in jobs[1..6].iter_mut().zip([
        ("name", json!("someone-else")),
        ("disabled", json!(true)),
        ("ephemeral", json!(true)),
        ("runner_group_id", json!(9)),
        ("labels", json!([{"name":"wrq-ci"}, {"name":"cpu-4"}])),
    ]) {
        let mut changed = runner(&current);
        changed[key] = value;
        let next = prepare(
            &listener,
            job,
            vec![ok(&changed)],
            Some(current.runner_id + 1),
        );
        assert_ne!(next.name, current.name);
        bootstrap::failed_start(job);
        current = next;
    }
    let missing = vec![
        ("404 Not Found", String::new()),
        ok(&json!({"runners": [], "total_count": 0})),
    ];
    prepare(&listener, &mut jobs[6], missing, Some(47));
}

// r[verify ci.gitea-registration]
#[test]
fn gitea_does_not_lend_a_registration_across_scopes_or_job_images() {
    let (_dir, listener, mut jobs) = jobs(5);
    prepare(&listener, &mut jobs[0], vec![], Some(51));
    bootstrap::failed_start(&jobs[0]);
    jobs[1].gitea_ci.as_mut().unwrap().repository = "org/another".into();
    jobs[2].gitea_ci.as_mut().unwrap().forge_name = Some("another".into());
    jobs[3].gitea_ci.as_mut().unwrap().config.job_image = "other:v1".into();
    jobs[4].gitea_ci.as_mut().unwrap().labels.pop();
    for (job, id) in jobs[1..].iter_mut().zip(52..) {
        prepare(&listener, job, vec![], Some(id));
    }
}
