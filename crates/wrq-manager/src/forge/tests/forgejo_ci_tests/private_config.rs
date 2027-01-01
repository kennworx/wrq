fn private_file(path: &Path, mode: u32, text: &str) {
    let _removed = std::fs::remove_file(path);
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn pooled_ci_configs_share_the_cpuset_and_limit_each_profile() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    for (handle, cpus) in [("a", 2), ("b", 4)] {
        let profile = CiProfile {
            cpus,
            memory_mib: 8192,
        };
        let request = ci_job_request(handle, "owner/repo", profile, &forgejo).unwrap();
        crate::forgejo_ci::prepare_with_source(
            &request,
            &Registration::read(&request.registration_file).unwrap(),
            &[2, 3, 4, 5],
            "network",
            ("ci-j", "r1", "host"),
            None,
            Some(cpus),
        )
        .unwrap();
        let written = std::fs::read_to_string(&request.config_file).unwrap();
        assert!(
            written.contains("--cpuset-cpus 2,3,4,5 --memory 8192m"),
            "{written}"
        );
        assert!(written.contains(&format!("--cpus {cpus}")), "{written}");
    }
}

// r[verify ci.registration-files]
#[test]
fn the_config_is_written_for_the_pinned_cpus_readable_by_its_owner_only() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let config = host("u", "/t", &dir.path().join("cfg/nested").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    prepare(&request, &[2, 3, 5, 6], "network", ("ci-j", "r1", "host")).unwrap();
    let written: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&request.config_file).unwrap()).unwrap();
    assert_eq!(
        written["container"]["options"],
        "--cpuset-cpus 2,3,5,6 --memory 8192m --label wrq.managed=true --label wrq.component=ci-task \
         --label wrq.job=ci-j --label wrq.runner=r1 --label wrq.host=host -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960"
    );
    assert_eq!(mode(&request.config_file), 0o600);
    // A config left by an earlier start with wider permissions is narrowed, not trusted.
    std::fs::set_permissions(&request.config_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(std::fs::read_to_string(&request.config_file)
        .unwrap()
        .contains("--cpuset-cpus 0 "));
    assert_eq!(mode(&request.config_file), 0o600);
    // A directory that cannot be made is an error naming what failed, not a panic.
    std::fs::write(dir.path().join("file"), "").unwrap();
    let mut blocked = request.clone();
    blocked.config_file = dir.path().join("file/inside.yaml");
    let error = prepare(&blocked, &[0], "network", ("ci-j", "r1", "host")).unwrap_err();
    assert!(error.to_string().contains("config directory"), "{error}");
}

#[test]
fn a_registration_that_is_not_a_private_regular_file_is_refused_before_anything_is_written() {
    let dir = root();
    let registration = dir.path().join("registration");
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let refused = |request: &crate::forgejo_job::CiJobRequest| {
        let error = prepare(request, &[0], "network", ("ci-j", "r1", "host")).unwrap_err();
        assert!(error.to_string().contains("mode 600"), "{error}");
        assert!(!format!("{error:#}").contains("secret-value"), "{error:#}");
        assert!(!request.config_file.exists());
    };
    refused(&request); // missing
    for wide in [0o644, 0o640, 0o400, 0o700] {
        private_file(&registration, wide, "secret-value");
        refused(&request);
    }
    std::fs::remove_file(&registration).unwrap();
    std::fs::create_dir(&registration).unwrap();
    std::fs::set_permissions(&registration, std::fs::Permissions::from_mode(0o600)).unwrap();
    refused(&request); // a directory
    std::fs::remove_dir(&registration).unwrap();
    private_file(&registration, 0o600, &runner_json());
    prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
}

// r[verify ci.registration-files]
// r[verify ci.registration-redaction]
#[test]
fn a_malformed_registration_is_refused_with_its_line_before_anything_is_written() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(
        &registration,
        0o600,
        &format!("server:\n  connections: [{TOKEN}\n"),
    );
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let Err(error) = prepare(&request, &[0], "network", ("ci-j", "r1", "host")) else {
        panic!("a malformed registration was accepted");
    };
    let check = |error: anyhow::Error| {
        assert!(!format!("{error:#}").contains(TOKEN));
        assert!(error.to_string().contains("malformed"), "{error:#}");
        assert!(error.to_string().contains("line 3"), "{error:#}");
    };
    check(error);
    let mut local = request;
    let snapshot = local.freeze_registration(dir.path()).unwrap().unwrap();
    let tree = dir.path().join("archives/job");
    check(crate::forgejo_ci::resolve_registration(&mut local, &tree).unwrap_err());
    assert!(!local.config_file.exists());
    drop(snapshot);
    let path = local.registration_snapshot_path(dir.path()).unwrap().unwrap();
    assert!(!path.exists());
}

#[test]
fn frozen_connections_preserve_order_and_refuse_incomplete_credentials() {
    let dir = root();
    let source = dir.path().join("registration");
    let card = format!("{}      labels:\n        - z:docker://first\n        - a:docker://last\n", connections());
    private_file(&source, 0o600, &card);
    let config = host("u", &source.to_string_lossy(), &dir.path().join("cfg").to_string_lossy());
    let mut request = ci_job_request("h", "o/r", CiProfile::DEFAULT, config.only_forgejo().unwrap()).unwrap();
    let snapshot = request.freeze_registration(dir.path()).unwrap().unwrap();
    std::fs::remove_file(source).unwrap();
    let tree = dir.path().join("archives/job");
    let mut local = request.clone();
    let restored = crate::forgejo_ci::resolve_registration(&mut local, &tree).unwrap();
    assert!(restored == Registration::parse(&card).unwrap());
    let db = rusqlite::Connection::open(&snapshot).unwrap();
    db.execute("DELETE FROM forgejo_label WHERE position=1", []).unwrap();
    drop(db);
    let error = request.load_registration_for_runner(&tree).unwrap_err();
    assert!(!format!("{error:#}").contains(TOKEN));
    assert!(request.registration_bytes.is_none());
}

#[test]
fn registration_start_errors_never_echo_yaml_keys() {
    let dir = root();
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let forgejo = config.only_forgejo().unwrap();
    for yaml in [
        format!("{TOKEN}: 1\n{TOKEN}: 2\n"),
        format!("server:\n  connections:\n    {TOKEN}: {{}}\n"),
    ] {
        let mut request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, forgejo).unwrap();
        request.registration_bytes = Some(crate::forgejo_job::SecretBytes(yaml.into_bytes()));
        let error = crate::forgejo_ci::resolve_registration(&mut request, dir.path()).unwrap_err();
        assert!(!format!("{error:#}").contains(TOKEN));
        assert!(!request.config_file.exists());
    }
}

// r[verify ci.registration-files]
#[test]
fn inline_registration_does_not_overwrite_existing_files() {
    let dir = root();
    let config = host("u", "/t", &dir.path().to_string_lossy());
    let forgejo = config.only_forgejo().unwrap();
    let mut request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, forgejo).unwrap();
    request.registration_bytes = Some(crate::forgejo_job::SecretBytes(runner_json().into_bytes()));
    let old = request.config_file.with_extension("runner");
    private_file(&old, 0o600, "existing registration");
    crate::forgejo_ci::resolve_registration(&mut request, dir.path()).unwrap();
    assert_eq!(std::fs::read_to_string(old).unwrap(), "existing registration");
    assert_eq!(mode(&request.registration_file), 0o600);
    assert_eq!(
        std::fs::read_to_string(request.registration_file).unwrap(),
        runner_json()
    );
}

#[test]
fn a_connections_registration_goes_into_the_private_config_and_is_not_copied_as_runner() {
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &connections());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.job_label = Some("wrq-ci".to_owned());
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let prepared = prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(prepared.config_has_token);
    let targets: Vec<_> = prepared
        .files
        .iter()
        .map(|(_, target)| target.as_str())
        .collect();
    assert_eq!(targets, ["/data/config.yaml"]);
    let written: serde_norway::Value =
        serde_norway::from_str(&std::fs::read_to_string(&request.config_file).unwrap()).unwrap();
    assert_eq!(written["server"]["connections"]["forgejo"]["token"], TOKEN);
    assert_eq!(
        written["server"]["connections"]["forgejo"]["labels"][0],
        "wrq-ci:docker://docker.io/library/node:lts-trixie"
    );
    assert_eq!(mode(&request.config_file), 0o600);
    // The `.runner` format keeps its file and puts no token in the config.
    private_file(&registration, 0o600, &runner_json());
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let prepared = prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    assert!(!prepared.config_has_token);
    assert_eq!(prepared.files.len(), 2);
    assert!(!std::fs::read_to_string(&request.config_file)
        .unwrap()
        .contains(TOKEN));
}

// r[verify ci.registration-redaction]
#[test]
fn the_token_of_a_connections_registration_reaches_no_docker_call() {
    use crate::forgejo_ci::Prepared;
    use wrq_core::JobFile;
    use wrq_runner::{RunRequest, Runner, RunnerConfig};
    let fake = wrq_runner::MockEngine::install();
    let dir = root();
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &connections());
    let config = host("u", "/t", &dir.path().join("cfg").to_string_lossy());
    let mut forgejo = config.only_forgejo().unwrap().clone();
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    let request = ci_job_request("h", "owner/repo", CiProfile::DEFAULT, &forgejo).unwrap();
    let Prepared { files, .. } =
        prepare(&request, &[0], "network", ("ci-j", "r1", "host")).unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    // The fake Docker models no `forgejo-runner`: the same service sleeps in its place.
    std::fs::write(
        tree.join(crate::forgejo_job::COMPOSE_FILE),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse(&request.job_file()).unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-token-{}", std::process::id()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "token",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0, 1, 2, 3],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &files,
        )
        .unwrap();
    let calls = fake.calls();
    assert_ne!(calls.len(), 0);
    assert!(
        calls
            .iter()
            .all(|call| !format!("{call:?}").contains(TOKEN)),
        "{calls:?}"
    );
    assert_eq!(attempt.phase, Phase::Running);
    runner.cancel("token").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn a_problem_is_reported_once_per_change() {
    let mut poller = CiPoller::default();
    let say =
        |poller: &mut CiPoller, problem: Option<&str>| poller.changed(problem.map(str::to_owned));
    assert_eq!(say(&mut poller, None), None);
    assert_eq!(
        say(&mut poller, Some("HTTP 500")).as_deref(),
        Some("wrq: Forgejo poll: HTTP 500")
    );
    assert_eq!(say(&mut poller, Some("HTTP 500")), None);
    assert!(say(&mut poller, Some("HTTP 502")).is_some());
    assert_eq!(
        say(&mut poller, None).as_deref(),
        Some("wrq: Forgejo poll recovered")
    );
    assert_eq!(say(&mut poller, None), None);
}
