// r[verify ci.workflow-ca]
#[test]
fn the_one_job_joins_the_network_and_gets_the_hosts_and_the_ca_from_the_config() {
    let mut config = forgejo(REACH);
    config.api_url = "https://git.example.test/api/v1".to_owned();
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_norway::Value = serde_norway::from_str(&request.compose()).unwrap();
    let service = &compose["services"]["job"];
    // Besides its own default network, an external one the project does not create.
    assert_eq!(service["networks"][0], "default");
    assert_eq!(service["networks"][1], "forgejo");
    assert_eq!(compose["networks"]["forgejo"]["external"], true);
    assert_eq!(service["extra_hosts"][0], "git.example.test:host-gateway");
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
    registration.instance = "https://git.example.test:8443/forge/".to_owned();
    let mut config = forgejo(REACH);
    config.image = "data.forgejo.org/forgejo/runner:13.2.0".to_owned();
    let request = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_json::Value =
        serde_norway::from_str(&request.compose_with_filter(None, Some(&registration))).unwrap();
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
        "https://git.example.test:8443/other/repo.git",
    ]);
    assert!(matched.status.success(), "{matched:?}");
    assert_eq!(matched.stdout, b"/etc/home-lan-ca/ca.crt\n");
    for other in [
        "https://git.example.test/repo.git",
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
            "https://git.example.test:8443/other/repo.git",
        ])
        .stdout,
        b"true\n"
    );

    config.ca_file = None;
    let plain = ci_job_request("h", "o/r", CiProfile::DEFAULT, &config).unwrap();
    let compose: serde_json::Value =
        serde_norway::from_str(&plain.compose_with_filter(None, Some(&registration))).unwrap();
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

// r[verify ci.workflow-ca]
#[test]
fn the_containers_the_runner_creates_get_the_hosts_the_ca_and_the_envs() {
    let mut config = forgejo(
        "network = \"forgejo\"\nextra_hosts = [\"git.example.test:host-gateway\", \"a:b\"]\nca_file = \"/srv/ca.crt\"\n",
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
            "--cpuset-cpus 0,1 --memory 8192m {LABELS} --add-host=git.example.test:host-gateway \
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
        "http.https://git.example.test/.sslCAInfo"
    );
    assert_eq!(envs["GIT_CONFIG_VALUE_0"], "/etc/home-lan-ca.crt");
}

#[test]
fn git_ca_origin_keeps_port_and_drops_path() {
    for (address, origin) in [
        (
            "https://git.example.test:8443/path",
            "https://git.example.test:8443",
        ),
        ("https://git.example.test/path", "https://git.example.test"),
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

// r[verify ci.pool-placement]
// r[verify ci.registration-redaction]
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
    let registration = crate::forgejo_ci::resolve_registration(&mut request, dir.path()).unwrap();
    assert_eq!(registration.instance, "https://git.example.test/");
    assert_eq!(
        std::fs::read(&request.registration_file).unwrap(),
        reg_json.as_bytes()
    );

    // Invalid UTF-8 and malformed inline registration errors are scrubbed of secret content.
    let mut bad_utf8 = request.clone();
    bad_utf8.registration_bytes = Some(crate::forgejo_job::SecretBytes(vec![0xff, 0xfe]));
    let utf8_err = crate::forgejo_ci::resolve_registration(&mut bad_utf8, dir.path())
        .unwrap_err()
        .to_string();
    assert!(utf8_err.contains("not valid UTF-8"), "{utf8_err}");

    let mut bad_parse = request;
    bad_parse.registration_bytes = Some(crate::forgejo_job::SecretBytes(
        b"super-secret-token-value-123".to_vec(),
    ));
    let parse_err = crate::forgejo_ci::resolve_registration(&mut bad_parse, dir.path())
        .unwrap_err()
        .to_string();
    assert!(
        parse_err.contains("cannot parse inline Forgejo registration"),
        "{parse_err}"
    );
    assert!(!parse_err.contains("super-secret-token-value-123"));
}
