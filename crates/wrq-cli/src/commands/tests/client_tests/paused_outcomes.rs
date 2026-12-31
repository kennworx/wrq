/// A job in the paused phase whose outcome is a pause of `kind`.
fn paused_as(kind: &str) -> wrq_manager::Job {
    let mut value = serde_json::to_value(job_with("Paused", &serde_json::json!(null))).unwrap();
    value["outcome"] = serde_json::json!({"Paused":{"kind":kind, "text":"at its 300s cap"}});
    serde_json::from_value(value).unwrap()
}

fn paused_report(kind: wrq_runner::PauseKind, reason: &str, happened: &str, options: &str) {
    use std::time::Duration;

    let owner = tempfile::tempdir_in("../../tmp").unwrap();
    let worktree = owner.path().canonicalize().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&worktree)
        .status()
        .unwrap()
        .success());
    let mut job = checkpointed("tlx");
    job.source.worktree = worktree.to_str().unwrap().to_owned();
    job.source.owner = Some("Ada".into());
    job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
        kind, reason,
    )));
    job.size = Some(wrq_core::Size::Medium);
    job.attempts = serde_json::from_value(serde_json::json!([
        {"attempt":0,"exit_code":75,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":1260}
    ])).unwrap();
    let cancel = kind == wrq_runner::PauseKind::ResumeFailed;
    let command = if cancel {
        "wrq cancel abc".into()
    } else {
        format!("wrq tla resume abc{options}")
    };
    let who = format!("Who: the job owner (\"Ada\"), from {}.", worktree.display());
    let expected = [
        happened,
        who.as_str(),
        command.as_str(),
        "If nobody acts: the job stays paused and keeps its checkpoint; logs may expire.",
    ];
    let mut reply = serde_json::to_value(wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let body = reply.to_string();
    // The summary cannot reconstruct the fixture's time; use the server's rendered lines.
    reply["jobs"][0]["attempts"] = serde_json::json!([]);
    reply["jobs"][0]["next_steps"] = serde_json::json!(expected);
    let summary = reply.to_string();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let config = http_config(&format!("http://{}", server.server_addr()));
    let responder = std::thread::spawn(move || {
        let next = || {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        for _ in 0..4 {
            let request = next();
            let response = if request.url().starts_with("/api/v1/client/ls") {
                &summary
            } else {
                &body
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    response.clone(),
                ))
                .unwrap();
        }
        let mut resume = next();
        assert_eq!(
            resume.url(),
            if cancel {
                "/api/v1/client/cancel"
            } else {
                "/api/v1/client/resume"
            }
        );
        let mut input = String::new();
        resume.as_reader().read_to_string(&mut input).unwrap();
        resume
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&input).unwrap()
    });
    for args in [
        &["status", "--all", "abc"][..],
        &["ls", "--all", "--paused"],
        &["status", "--all"],
        &["ls", "--all"],
    ] {
        let (parsed, _) =
            crate::cli::parse(std::iter::once("wrq").chain(args.iter().copied())).unwrap();
        let mut out = Vec::new();
        assert_eq!(crate::client::execute(&parsed, &mut out).unwrap(), 0);
        let out = String::from_utf8(out).unwrap();
        let lines: Vec<_> = out.lines().skip(1).map(str::trim).collect();
        assert_eq!(lines, expected);
    }
    let (parsed, _) = crate::cli::parse(command.split_whitespace()).unwrap();
    let original_dir = std::env::current_dir().unwrap();
    let config_path = config.path().canonicalize().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config_path);
    std::env::set_current_dir(&worktree).unwrap();
    let resumed = crate::client::execute(&parsed, &mut Vec::new());
    std::env::set_current_dir(original_dir).unwrap();
    assert_eq!(resumed.unwrap(), 0);
    let request = responder.join().unwrap();
    assert_eq!(request["id"], "abc");
    assert_eq!(request["worktree"], worktree.to_str().unwrap());
    let overrides = &request["resume"];
    if cancel {
        assert!(overrides.is_null());
    } else if kind == wrq_runner::PauseKind::Cap {
        assert_eq!(overrides["size"], "Big");
        assert!(overrides["timeout_secs"].is_null());
    } else {
        assert!(overrides["size"].is_null());
        assert!(overrides["timeout_secs"].is_null());
    }
}

// r[verify client.exit-status]
#[test]
fn paused_report_at_cap() {
    paused_report(
        wrq_runner::PauseKind::Cap,
        "at its 1200s cap",
        "Stopped at its 1200 s cap after 21m00s of running; the checkpoint is kept. It runs one worker per CPU of its size.",
        " --size big",
    );
}

#[test]
fn paused_report_interrupted() {
    paused_report(
        wrq_runner::PauseKind::Interrupted,
        "interrupted by a host restart",
        "Interrupted by a host restart; the checkpoint is kept. It runs one worker per CPU of its size.",
        "",
    );
}

#[test]
fn paused_report_resume_failed() {
    paused_report(
        wrq_runner::PauseKind::ResumeFailed,
        "after resume failed: engine stopped",
        "The resume failed: engine stopped; the checkpoint is kept. Cancel it.",
        "",
    );
}

#[test]
fn failed_resume_without_a_known_smaller_size_only_offers_cancellation() {
    let pause = wrq_runner::Pause::new(
        wrq_runner::PauseKind::ResumeFailed,
        "after resume failed: checker stopped",
    );
    let mut job = checkpointed("tlx");
    for size in [None, Some(wrq_core::Size::Small)] {
        job.size = size;
        let [happened, _, command, _] = job.pause_next_steps(&pause);
        assert!(happened.ends_with("Cancel it."));
        assert_eq!(command, "wrq cancel abc");
    }
}

#[test]
fn cap_resume_timeout_exceeds_the_time_already_run() {
    let pause = wrq_runner::Pause::new(wrq_runner::PauseKind::Cap, "at its 300s cap");
    let mut job = checkpointed("tlx");
    job.size = Some(wrq_core::Size::Big);
    job.prior_running_ms = 700_500;
    let [_, _, command, _] = job.pause_next_steps(&pause);
    assert_eq!(command, "wrq tla resume abc --timeout 701s --size big");
}
