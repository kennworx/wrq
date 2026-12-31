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

const REACH: &str = "network = \"forgejo\"\nextra_hosts = [\"git.example.test:host-gateway\"]\n\
                     ca_file = \"/srv/ca.crt\"\n";
