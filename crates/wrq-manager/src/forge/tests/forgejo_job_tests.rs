use crate::forgejo::{one_job_config, Reach};
use crate::forgejo_job::{ci_job_request, CiProfile, CiRequestError, CONFIG_TARGET, DATA_DIR};
use std::path::Path;
use std::time::Duration;
use wrq_core::{ForgejoConfig, HostConfig, JobId, JobKind, JobRequest, Ledger};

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

#[test]
fn the_compose_file_and_job_file_describe_the_one_job_without_shipping_a_tree() {
    use crate::forgejo_job::{ci_job_id, COMPOSE_FILE, JOB_NAME};
    let config = forgejo(
        "image = \"runner:9\"\nregistration_file = \"/secrets/reg\"\nconfig_dir = \"/cfg\"\ndocker_socket = \"/run/docker.host.sock\"\n",
    );
    // A quote in a handle is data: the compose file keeps it as one argument.
    let request = ci_job_request("h\"1", "owner/repo", profile(2, 4), &config).unwrap();
    let text = request.compose_with_filter(Some(Path::new("/host/ci-socket")), None);
    let service = &serde_norway::from_str::<serde_norway::Value>(&text).unwrap()["services"]["job"];
    assert_eq!(service["image"], "runner:9");
    assert_eq!(service["working_dir"], DATA_DIR);
    assert_eq!(service["command"][5], "h\"1");
    let binds: Vec<_> = service["volumes"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|volume| {
            (
                volume["source"].as_str().unwrap(),
                volume["target"].as_str().unwrap(),
                volume["read_only"].as_bool().unwrap(),
            )
        })
        .collect();
    // Only the daemon's socket is mounted, and the runner is told to use it; the config and the
    // registration are copied in, so neither is a mount.
    assert_eq!(binds, [("/host/ci-socket", "/run/wrq-ci", true)]);
    assert_eq!(
        service["environment"]["DOCKER_HOST"],
        "unix:///run/wrq-ci/docker.sock"
    );
    assert_eq!(service["security_opt"][0], "label=disable");
    // The runner image's own user 1000 cannot read the private files or use a root-owned socket.
    assert_eq!(service["user"], "0:0");
    // The compose file reads as a job's own: its mount is a host path, not in the tree.
    let tree = Path::new("/tree");
    let compose =
        wrq_core::Compose::load(tree, Path::new(COMPOSE_FILE), &|_| Ok(request.compose())).unwrap();
    assert!(compose
        .mount_problem(&["job".to_owned()].into_iter().collect())
        .is_none());

    let file = wrq_core::JobFile::parse(&request.job_file()).unwrap();
    let job = file.job(JOB_NAME).unwrap();
    assert_eq!(
        (job.resources.cpus, job.resources.memory.bytes()),
        (2, 4 << 30)
    );
    assert_eq!(job.timeout, Duration::from_mins(182));
    assert_eq!(
        (job.compose.as_path(), job.service.as_str()),
        (Path::new(COMPOSE_FILE), "job")
    );
    assert!(job.command.is_empty() && job.sidecars.is_empty());
    // The id is the handle's digest: stable, a valid job id, and free of the handle itself.
    let id = ci_job_id("h\"1");
    assert_eq!(id, ci_job_id("h\"1"));
    assert_ne!(id, ci_job_id("h\"2"));
    assert!(id.starts_with("ci-") && id.len() == 35 && !id.contains('h'));
    assert!(id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
}

#[test]
fn a_connection_announces_job_profile_priority_and_freeze_ready_labels_on_one_image() {
    let config = forgejo("job_label = \"wrq-ci\"\ncpu_values = [2]\nmemory_values_gib = [4]\njob_image = \"img:1\"\n");
    assert_eq!(
        crate::forgejo_job::connection_labels(&config),
        [
            "wrq-ci:docker://img:1",
            "cpu-2:docker://img:1",
            "mem-4:docker://img:1",
            "priority-low:docker://img:1",
            "priority-high:docker://img:1",
            "freeze-ready:docker://img:1"
        ]
    );
    let without = forgejo("cpu_values = [2]\nmemory_values_gib = [4]\n");
    assert_eq!(crate::forgejo_job::connection_labels(&without).len(), 5);
}

#[test]
fn a_connection_registration_is_merged_into_the_config_and_not_mounted_as_runner() {
    use crate::forgejo_registration::Registration;
    use crate::forgejo_registration_tests::{connections, runner_json, INSTANCE, TOKEN, UUID};
    let config = forgejo("job_label = \"wrq-ci\"\njob_image = \"img:1\"\n");
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let registration = Registration::parse(&connections()).unwrap();
    let text = request
        .config("0", "network", ("ci-j", "r1", "host"), Some(&registration))
        .unwrap();
    let generated: serde_norway::Value = serde_norway::from_str(&text).unwrap();
    let connection = &generated["server"]["connections"]["forgejo"];
    assert_eq!(connection["url"], INSTANCE);
    assert_eq!(connection["uuid"], UUID);
    assert_eq!(connection["token"], TOKEN);
    assert_eq!(connection["labels"][0], "wrq-ci:docker://img:1");
    assert_eq!(
        connection["labels"].as_sequence().map(Vec::len),
        Some(1 + 5 + 5 + 3)
    );
    assert_eq!(connection["labels"][13], "freeze-ready:docker://img:1");
    // The options and the timeout are the ones the `.runner` format gets.
    assert_eq!(
        generated["container"]["options"],
        format!("--cpuset-cpus 0 --memory 8192m {LABELS} -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960").as_str()
    );
    // Both at once would be refused by the runner ("server connection conflict"): copy one.
    let targets = |connection| {
        request
            .files(connection)
            .into_iter()
            .map(|(_, target)| target)
            .collect::<Vec<_>>()
    };
    assert_eq!(targets(true), [CONFIG_TARGET]);
    assert_eq!(targets(false), [CONFIG_TARGET, "/data/.runner"]);
    // The `.runner` format adds no connection to the config.
    let plain = Registration::parse(&runner_json()).unwrap();
    assert_eq!(plain.format, crate::forgejo_registration::Format::Runner);
    assert!(!request
        .config("0", "network", ("ci-j", "r1", "host"), None)
        .unwrap()
        .contains("token"));
}

/// The labels the one-job's config makes the runner announce, the way `.runner` or the connection
/// carries them: `runner.labels` in the one case, the connection's `labels` in the other.
fn announced(registration: &str) -> (Vec<String>, String) {
    use crate::forgejo_registration::{Format, Registration};
    let config = forgejo("job_label = \"wrq-ci\"\ncpu_values = [2]\nmemory_values_gib = [4]\njob_image = \"img:1\"\n");
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let registration = Registration::parse(registration).unwrap();
    let text = request
        .config("0", "network", ("ci-j", "r1", "host"), Some(&registration))
        .unwrap();
    let generated: serde_norway::Value = serde_norway::from_str(&text).unwrap();
    let labels = match registration.format {
        Format::Runner => &generated["runner"]["labels"],
        Format::Connections => &generated["server"]["connections"]["forgejo"]["labels"],
    };
    let labels = labels
        .as_sequence()
        .unwrap()
        .iter()
        .map(|label| label.as_str().unwrap().to_owned())
        .collect();
    (labels, text)
}

#[test]
fn a_runner_card_without_labels_announces_wrqs_labels_from_the_config_beside_it() {
    use crate::forgejo_registration_tests::{runner_json_without_labels, TOKEN};
    // The runner (13.2.0, `one-job`) declares what `runner.labels` holds and ignores the card's.
    let (labels, text) = announced(&runner_json_without_labels());
    assert_eq!(
        labels,
        [
            "wrq-ci:docker://img:1",
            "cpu-2:docker://img:1",
            "mem-4:docker://img:1",
            "priority-low:docker://img:1",
            "priority-high:docker://img:1",
            "freeze-ready:docker://img:1"
        ]
    );
    // The card stays a `.runner` file: no connection, so no token in the config.
    assert!(!text.contains(TOKEN) && !text.contains("connections:\n"));
}

#[test]
fn a_registration_with_labels_of_its_own_keeps_them() {
    use crate::forgejo_registration_tests::{connections_with_labels, runner_json};
    assert_eq!(announced(&runner_json()).0, ["wrq-ci:docker://x"]);
    assert_eq!(announced(&connections_with_labels()).0, ["own:docker://y"]);
}

#[test]
fn a_connection_without_labels_announces_wrqs_labels() {
    use crate::forgejo_registration_tests::connections;
    assert_eq!(
        announced(&connections()).0,
        [
            "wrq-ci:docker://img:1",
            "cpu-2:docker://img:1",
            "mem-4:docker://img:1",
            "priority-low:docker://img:1",
            "priority-high:docker://img:1",
            "freeze-ready:docker://img:1"
        ]
    );
}

const REACH: &str = "network = \"forgejo\"\nextra_hosts = [\"git.pve.local:host-gateway\"]\n\
                     ca_file = \"/srv/ca.crt\"\n";

#[test]
fn the_one_job_joins_the_network_and_gets_the_hosts_and_the_ca_from_the_config() {
    let mut config = forgejo(REACH);
    config.api_url = "https://git.pve.local/api/v1".to_owned();
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_norway::Value = serde_norway::from_str(&request.compose()).unwrap();
    let service = &compose["services"]["job"];
    // Besides its own default network, an external one the project does not create.
    assert_eq!(service["networks"][0], "default");
    assert_eq!(service["networks"][1], "forgejo");
    assert_eq!(compose["networks"]["forgejo"]["external"], true);
    assert_eq!(service["extra_hosts"][0], "git.pve.local:host-gateway");
    assert_eq!(
        service["environment"]["SSL_CERT_DIR"],
        "/etc/ssl/certs:/etc/home-lan-ca"
    );
    let ca = service["volumes"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|volume| volume["source"] == "/srv/ca.crt")
        .unwrap();
    assert_eq!(ca["target"], "/etc/home-lan-ca/ca.crt");
    assert_eq!(ca["read_only"], true);
    // wrq's own reading of a compose file accepts it: the CA is a host path, the network is not
    // one the project creates or labels.
    let loaded = wrq_core::Compose::load(Path::new("/tree"), Path::new("compose.yml"), &|_| {
        Ok(request.compose())
    })
    .unwrap();
    assert!(loaded
        .mount_problem(&["job".to_owned()].into_iter().collect())
        .is_none());
    assert!(!loaded.created_networks().contains(&"forgejo".to_owned()));
}

#[test]
fn one_job_native_git_matches_the_ca_against_the_original_remote_url() {
    let mut registration = crate::forgejo_registration::Registration::parse(
        &crate::forgejo_registration_tests::runner_json(),
    )
    .unwrap();
    registration.instance = "https://git.pve.local:8443/forge/".to_owned();
    let mut config = forgejo(REACH);
    config.image = "data.forgejo.org/forgejo/runner:13.2.0".to_owned();
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_json::Value =
        serde_json::from_str(&request.compose_with_filter(None, Some(&registration))).unwrap();
    let command: Vec<String> =
        serde_json::from_value(compose["services"]["job"]["command"].clone()).unwrap();
    assert!(command.ends_with(&request.command));
    let launcher = &command[..command.len() - request.command.len()];
    assert!(
        !launcher.is_empty(),
        "one-job has no native Git CA launcher"
    );

    // Run only local Git config lookup, substituting it for the one-job executable.
    let git = |args: &[&str]| {
        std::process::Command::new(&launcher[0])
            .args(launcher[1..].iter().map(|arg| arg.replace("$$", "$")))
            .args(["git", "config"])
            .args(args)
            .env("GIT_DIR", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("GIT_CONFIG")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.sslVerify")
            .env("GIT_CONFIG_VALUE_0", "true")
            .env("GIT_CONFIG_PARAMETERS", "'http.userAgent=existing'")
            .output()
            .unwrap()
    };
    let matched = git(&[
        "--get-urlmatch",
        "http.sslCAInfo",
        "https://git.pve.local:8443/other/repo.git",
    ]);
    assert!(matched.status.success(), "{matched:?}");
    assert_eq!(matched.stdout, b"/etc/home-lan-ca/ca.crt\n");
    for other in [
        "https://git.pve.local/repo.git",
        "https://code.forgejo.org/actions/checkout",
        "http://forgejo/api/v1",
    ] {
        let unmatched = git(&["--get-urlmatch", "http.sslCAInfo", other]);
        assert_eq!(unmatched.status.code(), Some(1), "{unmatched:?}");
    }
    assert_eq!(git(&["--get", "http.userAgent"]).stdout, b"existing\n");
    assert_eq!(
        git(&[
            "--get-urlmatch",
            "http.sslVerify",
            "https://git.pve.local:8443/other/repo.git",
        ])
        .stdout,
        b"true\n"
    );

    config.ca_file = None;
    let plain = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_json::Value =
        serde_json::from_str(&plain.compose_with_filter(None, Some(&registration))).unwrap();
    assert_eq!(
        compose["services"]["job"]["command"],
        serde_json::json!(plain.command)
    );
    assert_eq!(
        compose["services"]["job"]["environment"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_containers_the_runner_creates_get_the_hosts_the_ca_and_the_envs() {
    let mut config = forgejo(
        "network = \"forgejo\"\nextra_hosts = [\"git.pve.local:host-gateway\", \"a:b\"]\nca_file = \"/srv/ca.crt\"\n",
    );
    config.api_url = "http://forgejo:3000/api/v1".to_owned();
    let registration = crate::forgejo_registration::Registration::parse(
        &crate::forgejo_registration_tests::runner_json(),
    )
    .unwrap();
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let generated: serde_norway::Value = serde_norway::from_str(
        &request
            .config(
                "0,1",
                "network",
                ("ci-j", "r1", "host"),
                Some(&registration),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        generated["container"]["options"],
        format!(
            "--cpuset-cpus 0,1 --memory 8192m {LABELS} --add-host=git.pve.local:host-gateway \
             --add-host=a:b -v /srv/ca.crt:/etc/home-lan-ca.crt:ro -v wrq-tools:/opt/wrq/tools -e WRQ_TOOLS_MAX_BYTES=42949672960"
        )
        .as_str()
    );
    // The job's own network stays the labelled default one; the instance is reached by the hosts.
    assert_eq!(generated["container"]["network"], "network");
    let envs = &generated["runner"]["envs"];
    assert_eq!(envs["NODE_EXTRA_CA_CERTS"], "/etc/home-lan-ca.crt");
    assert_eq!(envs["GIT_CONFIG_COUNT"], "1");
    assert_eq!(
        envs["GIT_CONFIG_KEY_0"],
        "http.https://git.pve.local/.sslCAInfo"
    );
    assert_eq!(envs["GIT_CONFIG_VALUE_0"], "/etc/home-lan-ca.crt");
}

#[test]
fn git_ca_origin_keeps_port_and_drops_path() {
    for (address, origin) in [
        (
            "https://git.pve.local:8443/path",
            "https://git.pve.local:8443",
        ),
        ("https://git.pve.local/path", "https://git.pve.local"),
    ] {
        let mut registration = crate::forgejo_registration::Registration::parse(
            &crate::forgejo_registration_tests::runner_json(),
        )
        .unwrap();
        registration.instance = address.to_owned();
        let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &forgejo(REACH)).unwrap();
        let generated: serde_norway::Value = serde_norway::from_str(
            &request
                .config("0", "network", ("ci-j", "r1", "host"), Some(&registration))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            generated["runner"]["envs"]["GIT_CONFIG_KEY_0"],
            format!("http.{origin}/.sslCAInfo")
        );
    }
}

#[test]
fn a_config_without_the_reach_keys_changes_nothing() {
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &forgejo("")).unwrap();
    let compose: serde_norway::Value = serde_norway::from_str(&request.compose()).unwrap();
    assert!(compose.get("networks").is_none());
    let service = compose["services"]["job"].as_mapping().unwrap();
    assert!(service.get("networks").is_none() && service.get("extra_hosts").is_none());
    assert!(compose["services"]["job"]["environment"]
        .get("SSL_CERT_DIR")
        .is_none());
    let generated = request
        .config("0", "network", ("ci-j", "r1", "host"), None)
        .unwrap();
    let plain = one_job_config(
        "0",
        "8192m",
        3 * 3600,
        "network",
        ("ci-j", "r1", "host"),
        None,
        &Reach::default(),
        true,
    )
    .unwrap();
    assert_eq!(generated, plain);
}

#[test]
fn inline_registration_and_ca_with_podman_socket_are_unpinned_for_pool_spread() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let reg_path = dir.path().join("registration.json");
    let reg_json = crate::forgejo_registration_tests::runner_json();
    std::fs::write(&reg_path, &reg_json).unwrap();
    std::fs::set_permissions(&reg_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let ca_path = dir.path().join("ca.crt");
    let ca_pem = b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n";
    std::fs::write(&ca_path, ca_pem).unwrap();

    let mut config = forgejo(&format!(
        "docker_socket = \"/run/user/1000/podman/podman.sock\"\nca_file = \"{}\"\n",
        ca_path.display()
    ));
    config.registration_file = reg_path.display().to_string();

    let mut request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    assert!(request.registration_bytes.is_some());
    assert!(format!("{request:?}").contains("<redacted>"));
    assert!(!format!("{request:?}").contains(&reg_json));
    assert_eq!(request.ca_cert_pem.as_deref(), Some(ca_pem.as_slice()));
    assert!(!request.requires_settings_host());

    // Directory path as ca_file is ignored (non-regular file fails closed to None).
    let dir_ca = forgejo(&format!("ca_file = \"{}\"\n", dir.path().display()));
    assert_eq!(
        ci_job_request("h", "o/r", CiProfile::DEFAULT, &dir_ca)
            .unwrap()
            .ca_cert_pem,
        None
    );

    let host_ca = dir.path().join("placements/ci-1/ca.crt");
    request.set_ca_file_path(&host_ca);
    assert_eq!(
        request.reach.ca_file.as_deref(),
        Some(host_ca.to_str().unwrap())
    );
    assert!(request.mounts.iter().any(|m| {
        m.source == host_ca && m.target == std::path::Path::new("/etc/home-lan-ca/ca.crt")
    }));

    // Runner resolves inline registration bytes without needing the manager's path on disk.
    request.config_file = dir.path().join("out/job.yaml");
    request.registration_file = std::path::PathBuf::from("/nonexistent/on/runner");
    let registration = crate::forgejo_ci::resolve_registration(&mut request).unwrap();
    assert_eq!(registration.instance, "https://git.pve.local/");
    assert!(request.registration_file.exists());

    // Invalid UTF-8 and malformed inline registration errors are scrubbed of secret content.
    let mut bad_utf8 = request.clone();
    bad_utf8.registration_bytes = Some(crate::forgejo_job::SecretBytes(vec![0xff, 0xfe]));
    let utf8_err = crate::forgejo_ci::resolve_registration(&mut bad_utf8)
        .unwrap_err()
        .to_string();
    assert!(utf8_err.contains("not valid UTF-8"), "{utf8_err}");

    let mut bad_parse = request;
    bad_parse.registration_bytes = Some(crate::forgejo_job::SecretBytes(
        b"super-secret-token-value-123".to_vec(),
    ));
    let parse_err = crate::forgejo_ci::resolve_registration(&mut bad_parse)
        .unwrap_err()
        .to_string();
    assert!(
        parse_err.contains("cannot parse inline Forgejo registration"),
        "{parse_err}"
    );
    assert!(!parse_err.contains("super-secret-token-value-123"));
}
