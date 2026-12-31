#[test]
fn gitea_poll_projects_pages_to_waiting_jobs_even_when_the_server_clamps_the_limit() {
    let (dir, settings, server) = fake_api([page(1, 3, &[10, 11]), page(2, 3, &[12])]);
    let (jobs, complete) = <Gitea as ForgeAdapter>::poll(&settings).unwrap();
    assert!(!complete, "offset pages are not a snapshot");
    assert_eq!(jobs.len(), 3);
    for ((repository, job), id) in jobs.iter().zip(["10", "11", "12"]) {
        assert_eq!(repository, "team/demo");
        assert_eq!(job.handle, id);
        assert_eq!(job.labels, ["wrq-ci", "cpu-2"]);
        assert_eq!(job.repo_id, 0);
        assert_eq!(job.run_id, 21);
        assert_eq!(job.name, "lint");
        assert_eq!(
            job.head_sha.as_deref(),
            Some("5bf524838322b151be46ff07626b9b61b1fef0ae")
        );
    }
    assert_eq!(
        Gitea::poll_credentials(&settings).as_deref(),
        Some("secret-gitea-token")
    );
    assert_eq!(
        Gitea::poll_interval(&settings),
        std::time::Duration::from_secs(2)
    );
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    assert!(Gitea::settings(&coordinator.state).is_none());
    let (repository, job) = &jobs[0];
    assert!(Gitea::provision(&settings, repository, job).is_err());
    server.join().unwrap();
}

// r[verify ci.poll-withdrawal]
#[test]
fn gitea_same_total_churn_is_not_authoritative_for_absence() {
    // Before page 2, 10 leaves and 13 joins: offset 2 in [11, 12, 13] skips 12.
    let (_dir, settings, server) = fake_api([page(1, 3, &[10, 11]), page(2, 3, &[13])]);
    let (jobs, complete) = <Gitea as ForgeAdapter>::poll(&settings).unwrap();
    let handles: Vec<_> = jobs.iter().map(|(_, job)| job.handle.as_str()).collect();
    assert_eq!(handles, ["10", "11", "13"]);
    assert!(!complete, "offset pages omitted continuously queued job 12");
    server.join().unwrap();
}

#[test]
fn gitea_clamped_first_page_matching_total_is_not_authoritative() {
    // The server clamps limit=50 to 2. Rows see [10, 11, 12]; Count sees [11, 12].
    let (_dir, settings, server) = fake_api([page(1, 2, &[10, 11])]);
    let mut out = Vec::new();
    let complete = super::check(&settings.api_url, &settings.token_file, &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("team/demo job 10") && out.contains("team/demo job 11"),
        "{out}"
    );
    assert!(
        !complete,
        "separate rows and count queries omitted queued job 12: {out}"
    );
    assert!(out.contains("poll incomplete"), "{out}");
    server.join().unwrap();
}

#[test]
fn gitea_poll_distinguishes_empty_and_incomplete_polls() {
    for (replies, count, complete) in [
        (vec![page(1, 0, &[])], 0, true),
        (vec![page(1, 1, &[])], 0, false),
        (vec![page(1, 2, &[10]), page(2, 2, &[])], 1, false),
        (vec![page(1, 2, &[10]), page(2, 2, &[10])], 1, false),
        (vec![page(1, 2, &[10]), page(2, 1, &[])], 1, false),
    ] {
        let (_dir, settings, server) = fake_api(replies);
        let (jobs, full) = Gitea::queued_jobs(&settings).unwrap();
        assert_eq!(jobs.len(), count);
        assert_eq!(full, complete);
        server.join().unwrap();
    }
    let (_dir, settings, server) =
        fake_api((1..=MAX_PAGES).map(|n| page(n, MAX_PAGES + 1, &[u64::try_from(n).unwrap()])));
    let (jobs, complete) = Gitea::queued_jobs(&settings).unwrap();
    assert_eq!(jobs.len(), MAX_PAGES);
    assert!(!complete);
    server.join().unwrap();
}

#[test]
fn gitea_run_metadata_uses_numeric_run_id_and_configured_origin() {
    const RUN: &str = r#"{"id":21,"actor":{"login":"author"},"event":"workflow_dispatch","head_sha":"abcdef0123","run_number":7,"display_title":"Run the gate","html_url":"https://git.test/git/team/demo/actions/runs/7"}"#;
    let (_dir, settings, server) = fake_api([
        page(1, 1, &[10]),
        (
            "/repos/team/demo/actions/runs/21".into(),
            "200 OK",
            RUN.into(),
        ),
        (
            "/repos/team/demo/actions/runs/21".into(),
            "200 OK",
            RUN.replace("\"id\":21", "\"id\":7"),
        ),
    ]);
    let (jobs, _) = Gitea::queued_jobs(&settings).unwrap();
    let run = jobs[0].run_metadata(&settings).unwrap();
    assert_eq!(run.actor.unwrap().login, "author");
    assert_eq!(run.event, "workflow_dispatch");
    assert_eq!(run.head_sha, "abcdef0123");
    assert_eq!(run.run_number, 7);
    assert_eq!(run.display_title, "Run the gate");
    assert_eq!(
        run.html_url,
        "https://git.test/git/team/demo/actions/runs/7"
    );
    assert!(jobs[0]
        .run_metadata(&settings)
        .unwrap_err()
        .to_string()
        .contains("id mismatch"));
    server.join().unwrap();
}

#[test]
fn gitea_check_reports_failures_and_partial_output_without_the_token() {
    let (route, ok, _) = page(1, 0, &[]);
    let cases = [
        (
            vec![(route.clone(), "403 Forbidden", "secret-gitea-token".into())],
            "HTTP 403",
            None,
        ),
        (
            vec![(route.clone(), "302 Found", String::new())],
            "HTTP 302",
            None,
        ),
        (
            vec![(route, ok, "not JSON".into())],
            "invalid Gitea response",
            None,
        ),
        (
            vec![page(1, 2, &[10]), page(2, 2, &[])],
            "poll incomplete",
            Some(false),
        ),
        (
            vec![page(1, 1, &[10])],
            "team/demo job 10 run 21",
            Some(false),
        ),
        (vec![page(1, 0, &[])], "0 queued Gitea jobs", Some(true)),
    ];
    for (replies, message, complete) in cases {
        let (_dir, settings, server) = fake_api(replies);
        let mut out = Vec::new();
        let result = super::check(&settings.api_url, &settings.token_file, &mut out);
        assert_eq!(result.as_ref().ok().copied(), complete, "{result:?}");
        let display = result.as_ref().err().map_or_else(
            || String::from_utf8(out).unwrap(),
            |error| format!("{error:#}"),
        );
        assert!(display.contains(message), "{display}");
        assert!(!display.contains("secret-gitea-token"), "{display}");
        server.join().unwrap();
    }
}

#[test]
fn gitea_check_reports_a_failed_output_write() {
    // A queued job fails while printing the row; an empty queue fails on the summary.
    for ids in [[10].as_slice(), &[]] {
        let (dir, settings, server) = fake_api([page(1, ids.len(), ids)]);
        let mut read_only = std::fs::File::open(dir.path().join("token")).unwrap();
        let error =
            super::check(&settings.api_url, &settings.token_file, &mut read_only).unwrap_err();
        assert!(error.is::<std::io::Error>(), "{error:#}");
        server.join().unwrap();
    }
}

#[test]
fn gitea_rejects_invalid_job_urls_and_tokens() {
    let (route, ok, body) = page(1, 1, &[10]);
    let replies = [
        (
            route.clone(),
            ok,
            body.replace("actions/jobs/10", "actions/jobs/11"),
        ),
        (
            route,
            ok,
            body.replace("api/v1/repos/team/demo", "elsewhere/team/demo"),
        ),
    ];
    let (_dir, settings, server) = fake_api(replies);
    for _ in 0..2 {
        assert_eq!(
            settings.queued_jobs().err().unwrap().to_string(),
            "invalid Gitea job URL"
        );
    }
    server.join().unwrap();
    let error = settings.queued_jobs().err().unwrap();
    assert_eq!(error.to_string(), "Gitea API request failed");
    std::fs::write(&settings.token_file, "secret\nheader").unwrap();
    assert_eq!(
        settings.queued_jobs().err().unwrap().to_string(),
        "invalid Gitea token"
    );
}
