//! Exercise the real credential handoff and claim checks with local-only GitHub responses.
#![expect(clippy::unwrap_used, reason = "fixture failures carry their call site")]

use super::*;
use crate::{
    forge::{
        forgejo_ci_tests::waiting,
        github_launch_tests::{github_host_toml, serve_http_sequence, write_token},
        registration::Availability,
    },
    github::Github,
    github_launch, Manager, SqliteStore,
};
use serde_json::json;
use std::net::TcpListener;
use wrq_core::HostConfig;
use wrq_runner::{Outcome, Phase};

fn fixture() -> (tempfile::TempDir, TcpListener, HostConfig) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let toml = github_host_toml(&url, &write_token(root.path()));
    let host = HostConfig::parse(&format!("{toml}reuse_registration = true\n")).unwrap();
    (root, listener, host)
}

fn request(host: &HostConfig) -> GithubCiRequest {
    let config = host.github_forges().next().unwrap().1;
    GithubCiRequest::from_waiting(
        config,
        "martynovs/wrq",
        42,
        99,
        vec!["wrq-ci".into(), "cpu-4".into()],
        crate::forgejo_job::CiProfile {
            cpus: 4,
            memory_mib: 8192,
        },
        crate::github::RunnerImage::Ordinary(&config.image),
    )
    .unwrap()
}

fn runner(name: &str) -> serde_json::Value {
    json!({
        "id": 88, "name": name, "status": "offline", "busy": false,
        "labels": [{"name": "cpu-4"}, {"name": "wrq-ci"}], "ephemeral": false
    })
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn configuration_uses_web_scope_not_rest_url() {
    let (_root, _listener, host) = fixture();
    let mut ci = request(&host);
    for (api, web) in [
        ("https://api.github.com", "https://github.com"),
        ("https://api.acme.ghe.com", "https://acme.ghe.com"),
        ("https://gh.example/api/v3", "https://gh.example"),
    ] {
        ci.api_url = api.into();
        assert_eq!(
            registration_url(&ci).unwrap().as_str(),
            format!("{web}/martynovs/wrq")
        );
    }
    ci.scope_prefix = "/orgs/acme".into();
    assert_eq!(
        registration_url(&ci).unwrap().as_str(),
        "https://gh.example/acme"
    );
    ci.api_url = "https://gh.example/unrelated".into();
    assert!(registration_url(&ci).is_err());
}

// r[verify ci.github-bootstrap]
#[test]
fn configure_only_in_private_directory_and_start_one_job_with_allowlisted_files() {
    let (root, listener, host) = fixture();
    let mut ci = request(&host);
    ci.scope_prefix = "/orgs/acme".into();
    ci.runner_group_id = 7;
    let install = root.path().canonicalize().unwrap();
    let scratch = tempfile::tempdir_in(&install).unwrap();
    let bin = install.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("Runner.Listener.dll"), "assembly").unwrap();
    fs::write(bin.join("dependency"), "runtime").unwrap();
    fs::write(install.join(".credentials"), "not-this-registration").unwrap();
    script(
        &bin.join("Runner.Listener"),
        r#"
        test "$(ls -ld . | cut -c1-10)" = 'drwx------'
        test -f bin/Runner.Listener.dll
        test ! -L bin/Runner.Listener.dll
        test -L bin/dependency
        test ! -e .credentials
        test "$ACTIONS_RUNNER_INPUT_TOKEN" = 'registration-only'
        test "$ACTIONS_RUNNER_INPUT_RUNNERGROUP" = 'Restricted CI'
        test "$ACTIONS_RUNNER_INPUT_LABELS" = 'wrq-ci,cpu-4'
        test "$*" = "configure --unattended --disableupdate --no-default-labels --url $6 --name wrq-stable"
        printf '\357\273\277{"agentId":88,"agentName":"%s","poolId":7,"gitHubUrl":"%s"}' "$8" "$6" > .runner
        cp .runner .runner_migrated
        echo '{"d":"ZA==","dp":"ZHA=","dq":"ZHE=","exponent":"AQAB","inverseQ":"aXE=","modulus":"bQ==","p":"cA==","q":"cQ=="}' > .credentials_rsaparams
        echo '{"scheme":"OAuth","data":{"clientId":"private-key","authorizationUrl":"https://auth.example","requireFipsCryptography":"True"}}' > .credentials
        echo '{"scheme":"OAuth","data":{"clientId":"migrated","authorizationUrl":"https://auth.example"}}' > .credentials_migrated
        mkdir _diag
        echo "$ACTIONS_RUNNER_INPUT_TOKEN" > _diag/trace
        echo "$ACTIONS_RUNNER_INPUT_TOKEN" > .env
    "#,
    );
    let mut registered = runner("wrq-stable");
    registered["runner_group_id"] = json!(7);
    let server = serve_http_sequence(
        listener,
        vec![
            ("200 OK", json!({"id":7,"name":"Restricted CI"}).to_string()),
            (
                "201 Created",
                json!({"token":"registration-only"}).to_string(),
            ),
            ("200 OK", registered.to_string()),
        ],
    );
    let configured = create(&ci, "api-only", "wrq-stable", &install, scratch.path()).unwrap();
    assert_eq!(configured.identity().0, 88);
    let config = configured.secret().unwrap();
    let paths: Vec<_> = server
        .join()
        .unwrap()
        .into_iter()
        .map(|(line, _)| line)
        .collect();
    assert_eq!(
        paths,
        [
            "GET /orgs/acme/actions/runner-groups/7 HTTP/1.1",
            "POST /orgs/acme/actions/runners/registration-token HTTP/1.1",
            "GET /orgs/acme/actions/runners/88 HTTP/1.1",
        ]
    );
    assert!(scratch.path().read_dir().unwrap().next().is_none());
    assert_eq!(
        fs::read_to_string(install.join(".credentials")).unwrap(),
        "not-this-registration"
    );
    ci.bootstrap = Some(config);
    let compose = ci.compose(None);
    let rendered: serde_json::Value = serde_norway::from_str(&compose).unwrap();
    let command = rendered["services"]["job"]["command"].as_array().unwrap();
    for text in [
        compose,
        format!("{ci:?}"),
        serde_json::to_string(&ci).unwrap(),
    ] {
        assert!(!text.contains("private-key"));
        assert!(!text.contains("registration-only"));
    }
    // Run the rendered command in two empty runner roots. No host paths or
    // setup diagnostics can be used to configure the second listener.
    for _ in 0..2 {
        let session = tempfile::tempdir_in(&install).unwrap();
        let cwd = session.path();
        let archive = cwd.join(Path::new(TARGET).file_name().unwrap());
        fs::write(&archive, &ci.bootstrap.as_ref().unwrap().0).unwrap();
        script(
            &cwd.join("run.sh"),
            r#"
            test ! -e .wrq-registration.tar
            test ! -e .env
            test ! -e _diag
            grep -q '"clientId":"private-key"' .credentials
            grep -q '"clientId":"migrated"' .credentials_migrated
            grep -q '"exponent":"AQAB"' .credentials_rsaparams
            cmp .runner .runner_migrated
            echo "$*" >> invocations
        "#,
        );
        let (shell, args) = command.split_first().unwrap();
        let status = Command::new(shell.as_str().unwrap())
            .args(args.iter().map(|arg| arg.as_str().unwrap()))
            .current_dir(cwd)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(cwd.join("invocations")).unwrap(),
            "--once\n"
        );
        for file in [
            ".runner",
            ".credentials",
            ".credentials_rsaparams",
            ".runner_migrated",
            ".credentials_migrated",
        ] {
            let mode = fs::metadata(cwd.join(file)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}

#[test]
fn configuration_failure_does_not_forward_diagnostics_or_follow_credential_links() {
    let (root, _listener, host) = fixture();
    let mut ci = request(&host);
    ci.runner_group_id = 2;
    let dir = root.path().canonicalize().unwrap();
    fs::create_dir(dir.join("bin")).unwrap();
    script(&dir.join("bin/Runner.Listener"), "exit 1");
    let scratch = tempfile::tempdir_in(&dir).unwrap();
    let error = create(&ci, "api", "mine", &dir, scratch.path())
        .err()
        .unwrap();
    assert!(error.to_string().contains("default group"));
    assert!(scratch.path().read_dir().unwrap().next().is_none());
    let mut command = Command::new("sh");
    command.args(["-c", "echo private-key >&2; exit 1"]);
    let error = configure(command, Duration::from_secs(2)).unwrap_err();
    assert!(!format!("{error:#}").contains("private-key"));
    let mut hang = Command::new("sh");
    hang.args(["-c", "while :; do :; done"]);
    assert!(configure(hang, Duration::ZERO)
        .unwrap_err()
        .to_string()
        .contains("timed out"));
    fs::write(
        dir.join(".runner"),
        r#"{"agentId":88,"agentName":"mine","poolId":1,"gitHubUrl":"https://github.com/o/r"}"#,
    )
    .unwrap();
    fs::write(dir.join(".credentials"),
        r#"{"scheme":"OAuth","data":{"clientId":"test","authorizationUrl":"https://auth.example"}}"#).unwrap();
    let collect = |name| ConfiguredRunner::read(&dir, name, 1, "https://github.com/o/r");
    assert!(collect("mine").is_err());
    let key = dir.join(".credentials_rsaparams");
    symlink(dir.join("gh-token"), &key).unwrap();
    assert!(collect("mine").is_err());
    fs::remove_file(&key).unwrap();
    fs::write(key,
        r#"{"d":"ZA==","dp":"ZHA=","dq":"ZHE=","exponent":"AQAB","inverseQ":"aXE=","modulus":"bQ==","p":"cA==","q":"cQ=="}"#).unwrap();
    assert!(collect("other").is_err());
    assert_eq!(collect("mine").unwrap().identity().0, 88);
}

#[test]
fn validation_distinguishes_live_stale_and_ambiguous_registrations() {
    let (_root, listener, host) = fixture();
    let mut ci = request(&host);
    ci.scope_prefix = "/orgs/acme".into();
    ci.runner_group_id = 7;
    let baseline = runner("mine");
    let changed = |key: &str, value| {
        let mut record = baseline.clone();
        record[key] = value;
        ("200 OK", record.to_string())
    };
    let server = serve_http_sequence(
        listener,
        vec![
            ("200 OK", baseline.to_string()),
            (
                "200 OK",
                json!({"runners":[{"id":88,"name":"mine"}]}).to_string(),
            ),
            changed("busy", json!(true)),
            changed("status", json!("online")),
            changed("runner_group_id", json!(3)),
            changed("labels", json!([{"name":"wrq-ci"}])),
            changed("ephemeral", json!(true)),
            changed("name", json!("other")),
            changed("status", json!("unknown")),
            ("503 Unavailable", "secret".into()),
            ("404 Not Found", String::new()),
            ("403 Forbidden", String::new()),
            ("404 Not Found", String::new()),
            ("200 OK", json!({"total_count":0,"runners":[]}).to_string()),
        ],
    );
    let check = || github_api::runner_availability(&ci, "token", 88, "mine");
    assert!(matches!(check(), Ok(Availability::Ready)));
    for _ in 0..2 {
        assert!(matches!(check(), Ok(Availability::Busy)));
    }
    for _ in 0..3 {
        assert!(matches!(check(), Ok(Availability::Retired)));
    }
    for _ in 0..4 {
        assert!(check().is_err());
    }
    assert!(matches!(check(), Ok(Availability::Retired)));
    let requests = server.join().unwrap();
    assert!(requests
        .iter()
        .any(|(line, _)| line.starts_with("GET /orgs/acme/actions/runner-groups/7/runners?")));
    assert!(requests.iter().all(|(line, _)| line.starts_with("GET ")));
}

fn jobs(root: &Path, host: HostConfig) -> [Job; 4] {
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let mut manager = Manager::open(store, root.into(), host, 30_000).unwrap();
    let mut queue = waiting(&["42", "43", "44", "45"]);
    for (repo, item) in &mut queue {
        *repo = "martynovs/wrq".into();
        item.labels = vec!["wrq-ci".into(), "cpu-4".into()];
    }
    manager
        .apply_named_ci_poll::<Github>(
            Some("github"),
            &queue,
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    [42, 43, 44, 45].map(|id| {
        manager
            .state
            .jobs
            .values()
            .find(|job| job.github_ci.as_ref().unwrap().job_id == id)
            .unwrap()
            .clone()
    })
}

#[test]
fn first_registration_needs_an_install_and_does_not_fall_back_to_jit_on_denial() {
    let (root, listener, host) = fixture();
    let [first, second, ..] = jobs(root.path(), host);
    let error = acquire(&first, first.github_ci.as_ref().unwrap(), "api-only", None).unwrap_err();
    assert!(error.to_string().contains("WRQ_GITHUB_RUNNER_DIR"));
    let install = root.path().canonicalize().unwrap();
    fs::create_dir(install.join("bin")).unwrap();
    script(&install.join("bin/Runner.Listener"), "exit 1");
    let server = serve_http_sequence(listener, vec![("403 Forbidden", "private-response".into())]);
    let error = acquire(
        &second,
        second.github_ci.as_ref().unwrap(),
        "api-only",
        Some(&install),
    )
    .unwrap_err();
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].0,
        "POST /repos/martynovs/wrq/actions/runners/registration-token HTTP/1.1"
    );
    assert!(!format!("{error:#}").contains("private-response"));
    assert!(registration::receipt(&second).is_none());
}

// r[verify ci.github-result]
// r[verify ci.github-cleanup]
#[test]
fn only_a_cleaned_exact_terminal_claim_can_release_a_github_lease() {
    let (root, listener, host) = fixture();
    let [first, probe, mut next, late] = jobs(root.path(), host);
    let secret = registration::acquire(
        &first,
        |_, _| anyhow::bail!("unexpected runner"),
        |name| Ok(crate::forge::registration_tests::identity(&first, 88, name)),
    )
    .unwrap();
    let receipt = registration::receipt(&first).unwrap();
    let terminal = json!({
        "id":42, "status":"completed", "conclusion":"success",
        "runner_id":88, "runner_name":receipt.name
    });
    let mut wrong = terminal.clone();
    wrong["runner_name"] = json!("someone-else");
    let server = serve_http_sequence(
        listener,
        vec![
            ("200 OK", wrong.to_string()),
            ("200 OK", json!({"id":42,"status":"queued"}).to_string()),
            ("200 OK", json!({"id":42,"status":"queued"}).to_string()),
            ("200 OK", terminal.to_string()),
            ("200 OK", runner(&receipt.name).to_string()),
            ("200 OK", terminal.to_string()),
            ("200 OK", json!({"id":44,"status":"queued"}).to_string()),
            ("200 OK", json!({"id":44,"status":"queued"}).to_string()),
            ("200 OK", json!({"id":44,"status":"queued"}).to_string()),
        ],
    );
    let settle = |job: &Job, cleaned| {
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.phase = Phase::Ended;
        attempt.cleaned = cleaned;
        attempt.outcome = Some(Outcome::Passed);
        github_launch::read_outcome(job, attempt)
            .join()
            .unwrap()
            .unwrap()
            .outcome
    };
    let assert_quarantined = |job: &Job| {
        let error = registration::acquire(
            job,
            |_, _| anyhow::bail!("leased credential offered"),
            |_| anyhow::bail!("new registration needed"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "new registration needed");
    };
    github_launch::cleanup_failed_start(&first);
    assert_eq!(settle(&first, false), Some(Outcome::Passed));
    assert!(matches!(settle(&first, true), Some(Outcome::Error(_))));
    assert_quarantined(&probe);
    assert_eq!(settle(&first, true), Some(Outcome::Passed));
    github_launch::prepare(&mut next).unwrap();
    assert_eq!(
        next.github_ci.as_ref().unwrap().bootstrap.as_ref(),
        Some(&secret)
    );
    assert_eq!(registration::receipt(&next).unwrap().name, receipt.name);
    assert_eq!(settle(&first, true), Some(Outcome::Passed));
    assert!(matches!(settle(&next, true), Some(Outcome::Error(_))));
    assert_quarantined(&late);
    assert!(server
        .join()
        .unwrap()
        .iter()
        .all(|(line, _)| line.starts_with("GET ")));
}
