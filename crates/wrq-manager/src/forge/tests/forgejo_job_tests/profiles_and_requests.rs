// r[verify ci.sizing-labels]
#[test]
fn sizing_labels_select_a_profile() {
    let config = forgejo("");
    assert_eq!(
        crate::forgejo_job::registration_labels(&config),
        [
            "cpu-1", "cpu-2", "cpu-4", "cpu-8", "cpu-16", "mem-2", "mem-4", "mem-8", "mem-16",
            "mem-32"
        ]
    );
    for (labels, expected) in [
        (vec!["docker"], profile(4, 8)),
        (vec!["cpu-8", "mem-16"], profile(8, 16)),
        (vec!["cpu-2"], profile(2, 8)),
        (vec!["mem-4"], profile(4, 4)),
    ] {
        assert_eq!(
            crate::forgejo_job::profile_for_labels(&labels, &config).unwrap(),
            (expected, false)
        );
    }
    for labels in [
        vec!["cpu-3"],
        vec!["mem-99"],
        vec!["cpu-x"],
        vec!["mem-"],
        vec!["cpu-2", "cpu-2"],
        vec!["mem-4", "mem-8"],
        vec!["cpu-02"],
    ] {
        crate::forgejo_job::profile_for_labels(&labels, &config).unwrap_err();
    }
}

// r[verify ci.sizing-labels]
#[test]
fn malformed_and_duplicate_freeze_ready_labels_are_refused() {
    let config = forgejo("");
    for (labels, reason) in [
        (
            vec!["freeze-ready", "freeze-ready"],
            "duplicate freeze-ready label: freeze-ready",
        ),
        (
            vec!["freeze-ready=yes"],
            "malformed freeze-ready label: freeze-ready=yes",
        ),
    ] {
        assert_eq!(
            crate::forgejo_job::profile_for_labels(&labels, &config).unwrap_err(),
            reason
        );
    }
}

const HOST: &str = "[cpus]\ngeneral = [0,1,2,3,4,5,6,7]\ntla = [8,9,10,11,12,13,14,15]\n\
                    [memory]\ntotal = \"101GiB\"\nreserve = \"1GiB\"\n";
const SECRET: &str = "s3cret-registration-uuid-and-token";

fn host(forgejo: &str) -> HostConfig {
    HostConfig::parse(&format!(
        "{HOST}[forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://forgejo/api/v1\"\nrepositories = [\"owner/repo\"]\ntoken_file = \"/t\"\n{forgejo}"
    ))
    .unwrap()
}

fn forgejo(extra: &str) -> ForgejoConfig {
    host(extra).only_forgejo().unwrap().clone()
}

const fn profile(cpus: u32, gib: u64) -> CiProfile {
    CiProfile {
        cpus,
        memory_mib: gib * 1024,
    }
}

#[test]
fn the_request_runs_one_job_in_the_runner_image() {
    let config = forgejo(
        "image = \"runner:9\"\nregistration_file = \"/secrets/reg\"\nconfig_dir = \"/cfg\"\ndocker_socket = \"/run/docker.host.sock\"\n",
    );
    let request = ci_job_request("h-1", "owner/repo", CiProfile::DEFAULT, &config).unwrap();
    assert_eq!(request.image, "runner:9");
    assert_eq!(
        request.command,
        [
            "forgejo-runner",
            "--config",
            CONFIG_TARGET,
            "one-job",
            "--handle",
            "h-1"
        ]
    );
    let compose: serde_json::Value = serde_json::from_str(&request.compose()).unwrap();
    assert_eq!(
        compose["services"]["job"]["command"],
        serde_json::json!(request.command)
    );
    let config: serde_norway::Value = serde_norway::from_str(
        &request
            .config("0", "network", ("ci-j", "r1", "host"), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(config["log"]["level"], "info");
    assert_eq!(request.working_dir, DATA_DIR);
    assert_eq!(request.repository, "owner/repo");
    assert!(request.config_file.starts_with("/cfg"));
    // The Docker socket is the only mount; the config and the registration are copied in.
    let mounts: Vec<_> = request
        .mounts
        .iter()
        .map(|mount| {
            (
                mount.source.as_path(),
                mount.target.as_path(),
                mount.read_only,
            )
        })
        .collect();
    assert_eq!(
        mounts,
        [(
            Path::new("/run/docker.host.sock"),
            Path::new("/var/run/docker.sock"),
            false
        )]
    );
    assert_eq!(
        request.files(false),
        [
            (request.config_file.clone(), CONFIG_TARGET.to_owned()),
            (
                Path::new("/secrets/reg").to_owned(),
                "/data/.runner".to_owned()
            ),
        ]
    );
}

const LABELS: &str = "--label wrq.managed=true --label wrq.component=ci-task \
                      --label wrq.job=ci-j --label wrq.runner=r1 --label wrq.host=host";

#[test]
fn task_options_include_available_source_labels() {
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &forgejo("")).unwrap();
    let base = request
        .config("0", "network", ("ci-j", "r1", "host"), None)
        .unwrap();
    let source = crate::http_tests::forgejo_source();
    for invalid in ["{", "{}", "container: {options: 3}"] {
        assert!(crate::forgejo_job::with_source_labels(invalid, Some((&source, "gate"))).is_err());
    }
    let config = crate::forgejo_job::with_source_labels(&base, Some((&source, "gate"))).unwrap();
    let value: serde_norway::Value = serde_norway::from_str(&config).unwrap();
    let options = value["container"]["options"].as_str().unwrap();
    assert!(options.contains(LABELS), "{options}");
    assert!(
        options.contains("--label wrq.source.project=sergey/ruex"),
        "{options}"
    );
    assert!(
        options.contains("--label wrq.source.commit=3a4b5c6d"),
        "{options}"
    );
    assert!(options.contains("--label wrq.source.run=2739"), "{options}");
    assert!(options.contains("--label wrq.name=gate"), "{options}");
    assert_eq!(
        crate::forgejo_job::with_source_labels(&base, None).unwrap(),
        base
    );
    let mut pending = source;
    pending.resolved_repository = false;
    pending.project = "repo-2".into();
    pending.commit = None;
    pending.run = None;
    let config = crate::forgejo_job::with_source_labels(&base, Some((&pending, "gate"))).unwrap();
    let value: serde_norway::Value = serde_norway::from_str(&config).unwrap();
    let options = value["container"]["options"].as_str().unwrap();
    assert!(options.contains(LABELS));
    assert!(options.contains("--label wrq.name=gate"));
    assert!(options.contains("--label wrq.source.project=repo-2"));
    assert!(options.contains("--label wrq.source.repo_id=2"));
    assert!(!options.contains("wrq.source.commit="));
    assert!(!options.contains("wrq.source.run="));
    pending.commit = Some(String::new());
    let empty = crate::forgejo_job::with_source_labels(&base, Some((&pending, ""))).unwrap();
    assert!(!empty.contains("wrq.source.commit="));
    assert!(!empty.contains("wrq.name="));
    let config =
        crate::forgejo_job::with_source_labels(&base, Some((&pending, "test's job"))).unwrap();
    let value: serde_norway::Value = serde_norway::from_str(&config).unwrap();
    assert!(value["container"]["options"]
        .as_str()
        .unwrap()
        .contains("--label wrq.name='test'\\''s job'"));
}

#[test]
fn task_container_options_include_host_label() {
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &forgejo("")).unwrap();
    let config = request
        .config("0", "network", ("ci-j", "r1", "host"), None)
        .unwrap();
    assert!(config.contains("--label wrq.host=host"), "{config}");
    assert!(config.contains("-v wrq-tools:/opt/wrq/tools"), "{config}");
}

#[test]
fn a_task_allows_the_tools_volume_by_default() {
    let config = forgejo("");
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let generated: serde_norway::Value = serde_norway::from_str(
        &request
            .config("0", "network", ("ci-j", "r1", "host"), None)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        generated["container"]["valid_volumes"],
        serde_norway::to_value(vec!["wrq-tools"]).unwrap()
    );
}

#[test]
fn configured_workflow_volumes_and_ca_are_allowed() {
    let config =
        forgejo("valid_volumes = [\"cargo-registry\", \"sccache\"]\nca_file = \"/srv/ca.crt\"\n");
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let generated: serde_norway::Value = serde_norway::from_str(
        &request
            .config("0", "network", ("ci-j", "r1", "host"), None)
            .unwrap(),
    )
    .unwrap();
    let allowed: Vec<String> =
        serde_norway::from_value(generated["container"]["valid_volumes"].clone()).unwrap();
    assert_eq!(
        allowed,
        ["cargo-registry", "sccache", "/srv/ca.crt", "wrq-tools"]
    );

    // Fake the exact-name case of forgejo-runner v13.2.0's sanitizeConfig
    // (act/container/docker/run.go): it retains allowed binds and warns for the rest.
    let binds = [
        "cargo-registry:/cargo",
        "other:/other",
        "/srv/ca.crt:/etc/home-lan-ca.crt:ro",
    ];
    let mut mounted = Vec::new();
    let mut warnings = Vec::new();
    for bind in binds {
        let source = bind.split(':').next().unwrap();
        if allowed.iter().any(|entry| entry == source) {
            mounted.push(bind);
        } else {
            warnings.push(format!("[{source}] is not a valid volume, will be ignored"));
        }
    }
    assert_eq!(
        mounted,
        [
            "cargo-registry:/cargo",
            "/srv/ca.crt:/etc/home-lan-ca.crt:ro"
        ]
    );
    assert_eq!(warnings, ["[other] is not a valid volume, will be ignored"]);
}

#[test]
fn volumes_without_ca_and_ca_already_listed() {
    for (extra, expected) in [
        ("valid_volumes = [\"cache\"]\n", vec!["cache", "wrq-tools"]),
        (
            "valid_volumes = [\"/ca\"]\nca_file = \"/ca\"\n",
            vec!["/ca", "wrq-tools"],
        ),
    ] {
        let config = forgejo(extra);
        let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
        let generated: serde_norway::Value = serde_norway::from_str(
            &request
                .config("0", "network", ("ci-j", "r1", "host"), None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            generated["container"]["valid_volumes"],
            serde_norway::to_value(expected).unwrap()
        );
    }
}

#[test]
fn profiles_set_the_limits_and_the_config_options() {
    let config = forgejo("");
    for (cpus, gib, cpuset, memory) in [
        (1, 2, "3", "2048m"),
        (4, 8, "0,1,2,3", "8192m"),
        (16, 32, "0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15", "32768m"),
    ] {
        let request = ci_job_request("h", "o/r", profile(cpus, gib), &config).unwrap();
        assert_eq!((request.cpus, request.memory_mib), (cpus, gib * 1024));
        let generated: serde_norway::Value = serde_norway::from_str(
            &request
                .config(cpuset, "network", ("ci-j", "r1", "host"), None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            generated["container"]["options"],
            format!("--cpuset-cpus {cpuset} --memory {memory} {LABELS} -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960").as_str()
        );
        assert_eq!(
            generated,
            serde_norway::from_str::<serde_norway::Value>(
                &one_job_config(
                    cpuset,
                    memory,
                    config.ci_cap_secs,
                    "network",
                    ("ci-j", "r1", "host"),
                    None,
                    &Reach::default(),
                    true,
                )
                .unwrap()
            )
            .unwrap()
        );
    }
}

#[test]
fn the_default_profile_is_four_cpus_and_eight_gib() {
    assert_eq!(
        (CiProfile::DEFAULT.cpus, CiProfile::DEFAULT.memory_mib),
        (4, 8192)
    );
}

#[test]
fn the_timeout_is_the_ci_cap_plus_the_grace_and_the_runner_gets_the_cap() {
    for (extra, cap, grace) in [
        ("", 3 * 3600, 120),
        ("ci_cap = \"30m\"\ngrace = \"1m\"\n", 1800, 60),
        ("ci_cap = \"1h\"\ngrace = \"0s\"\n", 3600, 0),
    ] {
        let config = forgejo(extra);
        let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
        assert_eq!(request.timeout, Duration::from_secs(cap + grace));
        let generated: serde_norway::Value = serde_norway::from_str(
            &request
                .config("0,1,2,3", "network", ("ci-j", "r1", "host"), None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(generated["runner"]["timeout"], format!("{cap}s").as_str());
    }
}

#[test]
fn the_timeout_addition_saturates() {
    let mut config = forgejo("");
    config.ci_cap_secs = u64::MAX;
    config.grace_secs = 1;
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    assert_eq!(request.timeout, Duration::from_secs(u64::MAX));
}

#[test]
fn each_job_gets_its_own_config_file_and_the_handle_is_not_in_the_path() {
    let config = forgejo("");
    let first = ci_job_request("a/b+c", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let again = ci_job_request("a/b+c", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let second = ci_job_request("a/b+d", "o/r", CiProfile::DEFAULT, &config).unwrap();
    assert_eq!(first.config_file, again.config_file);
    assert_ne!(first.config_file, second.config_file);
    assert_eq!(
        first.config_file.parent(),
        Some(Path::new(&config.config_dir))
    );
    assert!(!first.config_file.to_string_lossy().contains("a/b"));
}

#[test]
fn ci_outranks_tests_and_tla_in_the_ledger() {
    let config = forgejo("");
    let ci = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    assert_eq!(ci.priority, config.priority);
    assert!(ci.priority > JobKind::Container.default_priority());
    assert!(ci.priority > JobKind::Tla.default_priority());

    // Behind a running job that fills the general CPUs, the later CI job is admitted ahead of
    // the earlier test job when they free up.
    let mut ledger = Ledger::new(host(""));
    let test = |name: &str| JobRequest {
        id: JobId::new(name),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(8),
        memory_mib: Some(1024),
        size: None,
    };
    ledger.submit(test("running")).unwrap();
    assert_eq!(ledger.admit_all().len(), 1);
    ledger.submit(test("test")).unwrap();
    ledger.submit(ci.job_request(JobId::new("ci"))).unwrap();
    assert!(ledger.finish(&JobId::new("running")));
    assert_eq!(ledger.admit_next().unwrap().id, JobId::new("ci"));
    assert_eq!(ledger.waiting_ids(), [JobId::new("test")]);
}

#[test]
fn the_request_is_the_ledger_container_request_for_the_profile() {
    let ci = ci_job_request("h", "o/r", profile(2, 4), &forgejo("priority = 7\n")).unwrap();
    let request = ci.job_request(JobId::new("ci-1"));
    assert_eq!(
        (
            request.kind,
            request.priority,
            request.cpus,
            request.memory_mib,
            request.size
        ),
        (JobKind::Container, Some(7), Some(2), Some(4096), None)
    );
}

#[test]
fn a_bad_handle_or_profile_is_refused() {
    let config = forgejo("");
    for handle in ["", "-x", "a b", "a\nb", "a\0b", " "] {
        let error = ci_job_request(handle, "o/r", CiProfile::DEFAULT, &config).unwrap_err();
        assert!(matches!(error, CiRequestError::Handle), "{handle:?}");
    }
    for bad in [profile(0, 8), profile(4, 0)] {
        let error = ci_job_request("h", "o/r", bad, &config).unwrap_err();
        assert!(matches!(error, CiRequestError::Profile), "{error}");
    }
}

#[test]
fn no_secret_value_is_in_the_request_its_debug_output_or_an_error() {
    let mut registration = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut registration, SECRET.as_bytes()).unwrap();
    let config = forgejo(&format!(
        "registration_file = {:?}\n",
        registration.path().to_string_lossy()
    ));
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let text = format!(
        "{request:?} {} {}",
        request
            .config("0", "network", ("ci-j", "r1", "host"), None)
            .unwrap(),
        request.command.join(" ")
    );
    assert!(!text.contains(SECRET));
    assert!(text.contains(&*registration.path().to_string_lossy()));
    let errors = [
        ci_job_request("", "o/r", CiProfile::DEFAULT, &config).unwrap_err(),
        ci_job_request("h", "o/r", profile(0, 1), &config).unwrap_err(),
    ];
    for error in errors {
        assert!(!format!("{error} {error:?}").contains(SECRET));
    }
}
