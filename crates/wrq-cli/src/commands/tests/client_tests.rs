use crate::client::{
    attempt_timing, main_service, queue_hold_note, queue_status_text, recovering_note, replay,
    switching_note, write_attempt_waits, write_jobs, write_jobs_detail,
};
use wrq_runner::{LogLine, Stream};

#[test]
fn foreground_window_covers_delayed_submit_replay_and_last_renewal() {
    use crate::client::with_lease_window;
    use std::time::Duration;
    use wrq_coordinator::{Coordinator, Request, SqliteStore, Submission};

    std::env::set_var("WRQ_RECONNECT_SECS", "1200");
    std::env::set_var("WRQ_CALL_SECS", "120");
    std::env::set_var("WRQ_POLL_MS", "500");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.path().join("compose.yml"),
        "services: {job: {image: alpine}}\n",
    )
    .unwrap();
    let submission = with_lease_window(Submission {
        id: "gate-test".into(),
        source: crate::source::identify(dir.path()).unwrap().1,
        job_file: "[jobs.gate]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'".into(),
        name: "gate".into(),
        args: vec![],
        archive: crate::source::package(dir.path(), 1024 * 1024).unwrap().archive,
        lease: Some("secret".into()),
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: None,
        expect_source_sha256: None,
    }).unwrap();
    let worktree = submission.source.worktree.clone();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        660_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission);
    coordinator.handle(&submit, 1).unwrap();

    // The lease clock starts before the successful submit reply. Spend nearly the
    // 630 s submit allowance before replay, then exercise the renewal boundary.
    let submit_reply = 629_999;
    let replay_finished = submit_reply + 119_999;
    let first_failed = replay_finished + 120_000;
    let last_started = first_failed + 1_200_000 - 1;
    let last_arrived = last_started + 120_000;
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let serving = std::thread::spawn(move || {
        let next = || {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        next()
            .respond(wrq_runner::test_http::Response::empty(504))
            .unwrap();
        let request = next();
        assert!(
            !coordinator
                .expired(last_arrived)
                .contains(&"gate-test".into()),
            "lease would cancel the job before its final renewal arrives"
        );
        assert!(request
            .url()
            .starts_with("/api/v1/client/lease?id=gate-test"));
        let mut wait = Request::new("wait");
        wait.id = Some("gate-test".into());
        wait.lease = Some("secret".into());
        let reply = coordinator.handle(&wait, last_arrived).unwrap();
        assert_eq!(reply.jobs[0].phase, wrq_runner::Phase::Queued);
        assert!(coordinator.expired(last_arrived + 660_000).is_empty());
        request
            .respond(wrq_runner::test_http::Response::from_string(
                r#"{"renewed":true}"#,
            ))
            .unwrap();
    });
    let guard = crate::lease::LeaseGuard::start(
        base,
        "gate-test".into(),
        worktree,
        "secret".into(),
        Duration::from_millis(20),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    serving.join().unwrap();
    guard.finish().unwrap();
}

#[test]
fn runner_config_for_host_preserves_host_and_tla_cpus() {
    let parsed = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[4, 5, 6]\ngeneral=[16, 17]\n[memory]\ntotal='16GiB'\nreserve='2GiB'\n",
    )
    .unwrap();
    let topology = wrq_coordinator::cpu_discovery::runner_topology(&parsed);
    let runner_cfg = crate::client::runner_config_for_host(
        "pve2".into(),
        &parsed,
        topology.clone(),
        Some(std::time::Duration::from_secs(90)),
    );
    assert_eq!(runner_cfg.host, "pve2");
    assert_eq!(runner_cfg.tla_cpus, vec![4, 5, 6]);
    assert_eq!(runner_cfg.timeout_cap, std::time::Duration::from_secs(90));
    let serve_cfg = crate::client::runner_config_for_host("pve1".into(), &parsed, topology, None);
    assert_eq!(serve_cfg.host, "pve1");
    assert_eq!(serve_cfg.tla_cpus, vec![4, 5, 6]);
}

#[test]
fn switching_note_reports_only_an_actual_switch() {
    assert_eq!(switching_note(None), "");
    assert_eq!(
        switching_note(Some("v1".into())),
        "; switching to version v1"
    );
}

#[test]
fn split_state_command_uses_explicit_offline_paths() {
    use std::{fs, sync::atomic::AtomicBool};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let source = dir.path().join("snapshot");
    let output = dir.path().join("split");
    let pool = dir.path().join("pool.toml");
    fs::create_dir(&source).unwrap();
    let host = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    fs::write(dir.path().join("host.toml"), host).unwrap();
    fs::write(&pool, "[[hosts]]\nname='fixture'\ncontext='fake'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'").unwrap();
    let store = wrq_coordinator::SqliteStore::open(&source.join("state.sqlite")).unwrap();
    let mut coordinator = wrq_coordinator::Coordinator::open(
        store,
        source.clone(),
        wrq_core::HostConfig::parse(host).unwrap(),
        100,
    )
    .unwrap();
    coordinator
        .handle(&wrq_coordinator::Request::new("queue-hold"), 1)
        .unwrap();
    drop(coordinator);
    let (command, _) = crate::cli::parse([
        "wrq",
        "split-state",
        source.to_str().unwrap(),
        output.to_str().unwrap(),
        "--pool",
        pool.to_str().unwrap(),
        "--host",
        "fixture",
    ])
    .unwrap();
    let mut out = Vec::new();
    assert_eq!(
        crate::client::execute_with_stop(&command, &mut out, &AtomicBool::new(false)).unwrap(),
        0
    );
    assert!(output.join("READY").is_file());
    assert!(String::from_utf8(out)
        .unwrap()
        .starts_with("Split prepared in "));
}

#[test]
fn dispatch_rejects_missing_service_configs() {
    use crate::cli::Command;
    use std::sync::atomic::AtomicBool;
    let stop = AtomicBool::new(true);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let missing = root.path().join("missing");
    let sample_cfg = root.path().join("host.toml");
    std::fs::write(
        &sample_cfg,
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    for command in [
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: None,
            archive_cap: 1,
            listen_runners: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: Some("127.0.0.1:0".parse().unwrap()),
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: Some("127.0.0.1:0".parse().unwrap()),
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
        },
        Command::Runner {
            config: missing.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
            manager_cert_sha256: None,
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
            manager_cert_sha256: None,
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: Some("bad-hex".into()),
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: Some("not-an-endpoint-id".into()),
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        Command::Serve {
            config: missing.clone(),
            host: Some("test".into()),
            archive_cap: 1,
        },
    ] {
        assert!(crate::client::execute_with_stop(&command, &mut Vec::new(), &stop).is_err());
    }
    // Valid QUIC runner dispatch builds QuicRunnerOptions (may succeed if default root is writable).
    let _ = crate::client::execute_with_stop(
        &Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        &mut Vec::new(),
        &stop,
    );
    let mgr_id = wrq_coordinator::IrohSecretKey::generate()
        .public()
        .to_string();
    let _ = crate::client::execute_with_stop(
        &Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: Some(mgr_id.clone()),
            iroh_key_file: Some(root.path().join("runner-iroh.key")),
            iroh_relay: Some("disabled".into()),
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        &mut Vec::new(),
        &stop,
    );
    // Mutual exclusion, unconfigured None, and default iroh key/relay fallbacks.
    let parsed_cfg =
        wrq_core::HostConfig::parse(&std::fs::read_to_string(&sample_cfg).unwrap()).unwrap();
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        Some("127.0.0.1:9443".parse().unwrap()),
        Some(&mgr_id),
        None,
        None,
        None,
        None,
        None,
        Some("tok"),
        None,
    )
    .is_err());
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap()
    .is_none());
    let cred_file = root.path().join("gce.jwt");
    std::fs::write(&cred_file, "test-jwt-token\n").unwrap();
    let default_iroh = crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        Some(&mgr_id),
        None,
        None,
        Some(&cred_file),
        None,
        None,
        Some("tok"),
        None,
    )
    .unwrap()
    .expect("default iroh options");
    assert!(root.path().join("runner-iroh.key").is_file());
    let iroh_opts = default_iroh.iroh.expect("iroh");
    assert_eq!(iroh_opts.relay, wrq_coordinator::IrohRelayConfig::Default);
    assert_eq!(
        iroh_opts.enrollment_credential.as_deref(),
        Some("test-jwt-token")
    );
    // Missing enrollment credential file returns an error.
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        Some(&mgr_id),
        None,
        None,
        Some(&root.path().join("no-such.jwt")),
        None,
        None,
        Some("tok"),
        None,
    )
    .is_err());
    // Coordinate pool: dynamic --listen-runners only, plain static pool, iroh-only, elastic, and dual.
    let (dyn_pool, dyn_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        None,
        Some("127.0.0.1:0".parse().unwrap()),
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    assert!(dyn_pool.hosts.is_empty());
    let dyn_opts = dyn_opts.expect("dynamic quic options");
    assert!(dyn_opts.listen_addr.is_some());
    assert!(dyn_opts.iroh.is_none());

    let plain_pool = root.path().join("plain-pool.toml");
    std::fs::write(
        &plain_pool,
        "[[hosts]]\nname = \"local-1\"\ncontext = \"local-1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\n",
    )
    .unwrap();
    let (_plain, plain_quic) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&plain_pool),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(plain_quic.is_none());

    let runner_ep = wrq_coordinator::IrohSecretKey::generate().public();
    let iroh_pool = root.path().join("iroh-pool.toml");
    std::fs::write(
        &iroh_pool,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\n[[hosts]]\nname = \"cloud-1\"\ncontext = \"cloud-1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{runner_ep}\"\n"
        ),
    )
    .unwrap();
    let (_pool, quic_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&iroh_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let quic_opts = quic_opts.expect("iroh pool options");
    assert!(quic_opts.listen_addr.is_none());
    assert!(quic_opts.iroh.is_some());
    let (_pool, dual_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&iroh_pool),
        Some("127.0.0.1:0".parse().unwrap()),
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let dual_opts = dual_opts.expect("dual pool options");
    assert!(dual_opts.listen_addr.is_some());
    assert!(dual_opts.iroh.is_some());

    // Elastic group pool builds EnrollmentAuthority automatically.
    let elastic_pool = root.path().join("elastic-pool.toml");
    std::fs::write(
        &elastic_pool,
        "[mgr]\nkey_file = \"mgr.key\"\n\n[[elastic]]\nname = \"e1\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
    )
    .unwrap();
    let (_epool, e_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&elastic_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    assert!(e_opts.unwrap().iroh.unwrap().enrollment.is_some());

    // Persisted enrolled_hosts in state.sqlite are loaded into EnrollmentAuthority on restart.
    let db_path = root.path().join("state.sqlite");
    let store = wrq_coordinator::SqliteStore::open(&db_path).unwrap();
    let mut coord = wrq_coordinator::Coordinator::open_pool(
        store,
        root.path().to_path_buf(),
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let persisted_ep = wrq_coordinator::IrohSecretKey::generate().public();
    coord.state.enrolled_hosts.hosts.insert(
        "vm-saved".to_owned(),
        wrq_coordinator::EnrolledHost {
            host: "vm-saved".to_owned(),
            group: "e1".to_owned(),
            endpoint_id: persisted_ep.to_string(),
            platform: "linux/amd64".to_owned(),
            kinds: vec![wrq_core::JobKind::Container],
            host_config: parsed_cfg,
            enrolled_at_secs: 1,
            departed: false,
            phase: wrq_coordinator::ElasticHostPhase::Serving,
        },
    );
    let state = coord.state.clone();
    drop(coord);
    let mut save_store = wrq_coordinator::SqliteStore::open(&db_path).unwrap();
    wrq_coordinator::Store::save(&mut save_store, &state).unwrap();
    drop(save_store);
    let (_epool2, e_opts2) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&elastic_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let auth2 = e_opts2.unwrap().iroh.unwrap().enrollment.unwrap();
    assert_eq!(
        auth2
            .active_identities()
            .get(&persisted_ep)
            .map(String::as_str),
        Some("vm-saved")
    );

    // resolve_coordinate_options loads PeerRuntimeConfig with [mgr] + [[peers]], rejects missing [mgr],
    // and rejects combining iroh runner hosts with [[peers]] on one [mgr] identity.
    let peer_pool = root.path().join("peer-pool.toml");
    let friend_id = wrq_coordinator::IrohSecretKey::generate().public();
    std::fs::write(
        &peer_pool,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\
             [[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\njobs = [\"gate\"]\n"
        ),
    )
    .unwrap();
    let (_ppool, pquic, peer_cfg) = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_pool),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(pquic.is_none());
    let peer_cfg = peer_cfg.unwrap();
    assert_eq!(peer_cfg.peers.len(), 1);
    assert_eq!(peer_cfg.peers[0].name, "friend");

    let peer_no_mgr = root.path().join("peer-no-mgr.toml");
    std::fs::write(
        &peer_no_mgr,
        format!(
            "[[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\n"
        ),
    )
    .unwrap();
    let err = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_no_mgr),
        None,
        None,
        None,
        None,
    )
    .err()
    .expect("missing [mgr] must fail");
    assert!(err.to_string().contains("[mgr]"), "err: {err}");

    let peer_conflict = root.path().join("peer-conflict.toml");
    let runner_id = wrq_coordinator::IrohSecretKey::generate().public();
    std::fs::write(
        &peer_conflict,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\
             [[hosts]]\nname = \"h1\"\ncontext = \"local\"\nendpoint_id = \"{runner_id}\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\n"
        ),
    )
    .unwrap();
    let err = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_conflict),
        None,
        None,
        None,
        Some("tok"),
    )
    .err()
    .expect("iroh runner + peers conflict must fail");
    assert!(err.to_string().contains("[[peers]]"), "err: {err}");
}

#[test]
fn image_preview_renders_text_json_and_rejects_empty_reply() {
    let plan = || wrq_coordinator::Response {
        image_plan: Some(wrq_runner::ImagePrunePreview {
            text: "would remove 0 images\n".into(),
            would_remove: 0,
            keep: 1,
            bytes: 0,
        }),
        ..Default::default()
    };
    for json in [false, true] {
        let mut out = Vec::new();
        assert_eq!(
            crate::client::images_prune_with(false, json, &mut out, || Ok(plan())).unwrap(),
            0
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(if json {
            "\"would_remove\":0"
        } else {
            "would remove 0 images"
        }));
    }
    assert!(
        crate::client::images_prune_with(false, false, &mut Vec::new(), || Ok(Default::default()))
            .is_err()
    );
}

#[test]
fn image_build_operator_uses_one_explicit_exec_target() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    let http = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::env::set_var("WRQ_URL", format!("http://{}", http.server_addr()));
    std::env::set_var("WRQ_CALL_SECS", "1");
    std::env::set_var("WRQ_CONTEXT", "other-context");
    std::env::set_var("WRQ_RUNNER_CONTAINER", "other-container");
    let missing_target = crate::cli::parse(["wrq", "images", "build", "status"]).unwrap_err();
    assert_eq!(
        missing_target.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    let key = "a".repeat(64);
    let stop = std::sync::atomic::AtomicBool::new(false);
    for (action, args, report) in [
        ("status", vec!["status"], format!("{key} idle 60s")),
        (
            "stop",
            vec!["stop", &key],
            "verified terminal rejection".into(),
        ),
    ] {
        let verb = format!("images-build-{action}");
        let reply = serde_json::to_string(&wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            progress: report.clone(),
            ..Default::default()
        })
        .unwrap();
        fake.vm_response("canary", &verb, &reply);
        let (command, _) = crate::cli::parse(
            [
                "wrq",
                "images",
                "build",
                "--target",
                "canary-context/canary",
                "--host",
                "test",
            ]
            .into_iter()
            .chain(args),
        )
        .unwrap();
        let mut out = Vec::new();
        assert_eq!(
            crate::client::execute_with_stop(&command, &mut out, &stop).unwrap(),
            0
        );
        assert_eq!(out, format!("{report}\n").as_bytes());
    }
    let mut request = wrq_coordinator::Request::new("images-build-stop");
    request.host = Some("test".into());
    request.id = Some(key.clone());
    fake.vm_response("canary", "images-build-stop", "");
    let error = crate::transport::image_build(&request, "canary-context/canary").unwrap_err();
    assert!(error.to_string().contains("outcome unknown"));
    for (target, expected) in [
        ("canary-context", "--target must be"),
        ("canary-context/-invalid", "is not a name"),
    ] {
        let error = crate::transport::image_build(&request, target).unwrap_err();
        assert!(error.to_string().contains(expected));
    }
    let requests = fake.vm_requests();
    assert_eq!(requests.len(), 3, "no retries or fallback");
    for (body, id) in requests.iter().zip([None, Some(&key), Some(&key)]) {
        let req: wrq_coordinator::Request = serde_json::from_str(body).unwrap();
        assert_eq!(req.host.as_deref(), Some("test"));
        assert_eq!(req.id.as_ref(), id);
    }
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains("--context canary-context exec -i canary"))
            .count(),
        3
    );
    let status = wrq_coordinator::Request::new("images-build-status");
    let missing = crate::transport::image_build(&status, "canary-context/missing").unwrap_err();
    assert!(missing
        .to_string()
        .contains("no container missing on explicit Docker context canary-context"));
    assert!(http.try_recv().unwrap().is_none());
}

#[test]
fn clean_job_images_requires_both_flags_to_apply() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    std::env::remove_var("WRQ_URL");
    std::env::set_var("WRQ_RUNNER_CONTAINER", "wrq-runner");
    let reply = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        image_plan: Some(wrq_runner::ImagePrunePreview {
            text: "report\n".into(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "images-clean-job", &reply);
    fake.vm_response(
        "wrq-runner",
        "images-apply-job-clean",
        &format!("wrq: Finished batch 1/1\n{reply}"),
    );
    for (yes, engine_quiescent) in [(false, false), (true, false), (false, true), (true, true)] {
        let command = crate::cli::Command::Images {
            command: crate::cli::ImagesCommand::CleanJobImages {
                yes,
                engine_quiescent,
                min_age: None,
            },
        };
        let mut out = Vec::new();
        assert_eq!(
            crate::client::execute_with_stop(
                &command,
                &mut out,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
            0
        );
        assert_eq!(out, b"report\n");
    }
    fake.vm_response(
        "wrq-runner",
        "images-apply-job-clean",
        "wrq: Finished batch 1/2\n",
    );
    let error =
        crate::transport::image_cleanup(&wrq_coordinator::Request::new("images-apply-job-clean"))
            .unwrap_err()
            .to_string();
    assert!(
        error.contains("outcome unknown")
            && error.contains("keep the queue held")
            && error.contains("not retrying")
    );
    let requests: Vec<wrq_coordinator::Request> = fake
        .vm_requests()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        requests.iter().map(|r| r.verb.as_str()).collect::<Vec<_>>(),
        [
            "images-clean-job",
            "images-clean-job",
            "images-clean-job",
            "images-apply-job-clean",
            "images-apply-job-clean"
        ]
    );
    assert!(requests[3].engine_quiescent);
    let refusal = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("hold the queue first".into()),
        code: 64,
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "images-apply-job-clean", &refusal);
    let error =
        crate::transport::image_cleanup(&wrq_coordinator::Request::new("images-apply-job-clean"))
            .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        64
    );
}

#[test]
fn unavailable_managed_preview_still_prints_read_only_inventory() {
    let mut output = Vec::new();
    let result = crate::client::images_prune_inventory_with(
        false,
        false,
        &mut output,
        || {
            Err(crate::transport::RemoteFault {
                code: 2,
                message: "error: image retention metadata is not recorded yet".into(),
            }
            .into())
        },
        || {
            Ok(wrq_coordinator::Response {
                image_inventory: Some("unlabelled wrq-old age=1s\n".into()),
                ..Default::default()
            })
        },
    )
    .unwrap();
    assert_eq!(result, 2);
    assert!(String::from_utf8(output)
        .unwrap()
        .contains("unlabelled wrq-old"));
}

#[test]
fn image_inventory_json_is_one_document_and_yes_never_calls_inventory() {
    let mut output = Vec::new();
    let code = crate::client::images_prune_inventory_with(
        false,
        true,
        &mut output,
        || {
            Ok(wrq_coordinator::Response {
                image_plan: Some(wrq_runner::ImagePrunePreview {
                    text: "managed\n".into(),
                    would_remove: 0,
                    keep: 1,
                    bytes: 0,
                }),
                ..Default::default()
            })
        },
        || {
            Ok(wrq_coordinator::Response {
                image_inventory: Some("dangling one age=1s size=0B\n".into()),
                ..Default::default()
            })
        },
    )
    .unwrap();
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["managed"]["keep"], 1);
    assert!(value["inventory"].as_str().unwrap().contains("dangling"));
    assert_eq!(
        crate::client::images_prune_inventory_with(
            true,
            false,
            &mut Vec::new(),
            || panic!("managed called"),
            || panic!("inventory called")
        )
        .unwrap(),
        2
    );
}

#[test]
fn pool_dry_run_reports_unsupported_runner_operations() {
    for plan_fails in [true, false] {
        let error = crate::client::images_prune_inventory_with(
            false,
            false,
            &mut Vec::new(),
            || {
                if plan_fails {
                    Err(anyhow::anyhow!("unsupported: runner image plan: host 1"))
                } else {
                    Ok(wrq_coordinator::Response {
                        image_plan: Some(wrq_runner::ImagePrunePreview {
                            text: String::new(),
                            would_remove: 0,
                            keep: 0,
                            bytes: 0,
                        }),
                        ..Default::default()
                    })
                }
            },
            || Err(anyhow::anyhow!("unsupported: runner inventory: host 1")),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("unsupported") && error.contains("host 1"),
            "{error}"
        );
    }
}

#[test]
fn without_yes_nothing_is_removed() {
    let mut output = Vec::new();
    let result = crate::client::adoption_with(false, false, 86400, false, &mut output, |request| {
        assert_eq!(request.verb, "images-inventory");
        Ok(wrq_coordinator::Response {
            image_inventory: Some("would remove one\n".into()),
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(result, 0);
    assert!(String::from_utf8(output).unwrap().contains("would remove"));
}

#[test]
fn an_older_runner_without_the_operation_is_reported_as_unsupported() {
    let error = crate::client::adoption_with(true, false, 86400, false, &mut Vec::new(), |_| {
        Err(crate::transport::RemoteFault {
            code: 64,
            message: "unknown vm verb images-adopt-host".into(),
        }
        .into())
    })
    .unwrap_err();
    assert!(error.to_string().contains("unsupported"));
}

#[test]
fn dangling_flag_is_sent_with_adoption_policy() {
    let mut output = Vec::new();
    crate::client::adoption_with(true, false, 3600, true, &mut output, |request| {
        assert_eq!(request.verb, "images-adopt-host");
        assert_eq!(request.min_age_s, Some(3600));
        assert!(request.dangling);
        Ok(wrq_coordinator::Response {
            adopt_report: Some(wrq_runner::AdoptReport::default()),
            ..Default::default()
        })
    })
    .unwrap();
}

#[test]
fn adoption_renders_reports_and_errors() {
    let report = || wrq_runner::AdoptReport {
        removed: vec!["one".into()],
        skipped: vec![("two".into(), "used".into())],
        failed: vec![("three".into(), "failed".into())],
    };
    for json in [false, true] {
        let mut out = Vec::new();
        let code = crate::client::adoption_with(true, json, 0, false, &mut out, |_| {
            Ok(wrq_coordinator::Response {
                adopt_report: Some(report()),
                ..Default::default()
            })
        })
        .unwrap();
        assert_eq!(code, 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("one") && text.contains("two") && text.contains("three"));
    }
    let mut out = Vec::new();
    crate::client::adoption_with(false, true, 0, false, &mut out, |_| {
        Ok(wrq_coordinator::Response {
            image_inventory: Some("preview".into()),
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(serde_json::from_slice::<String>(&out).unwrap(), "preview");
    for yes in [true, false] {
        crate::client::adoption_with(yes, false, 0, false, &mut Vec::new(), |_| {
            Ok(wrq_coordinator::Response::default())
        })
        .unwrap_err();
    }
    let error = crate::client::adoption_with(true, false, 0, false, &mut Vec::new(), |_| {
        Err(anyhow::anyhow!("unavailable"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "unavailable");
}

#[test]
fn dispatch_refuses_confirmed_image_pruning() {
    use crate::cli::{Command, ImagesCommand};
    let command = Command::Images {
        command: ImagesCommand::Prune {
            host: None,
            dry_run: false,
            json: false,
            yes: true,
            adopt_unlabelled: false,
            base_images: false,
            min_age: 86400,
            dangling: false,
            preview_file: None,
            from_preview: None,
            clear_fence: None,
            clear_intake: None,
        },
    };
    assert_eq!(
        crate::client::execute_with_stop(
            &command,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(true)
        )
        .unwrap(),
        2
    );
}

#[test]
fn silent_http_replay_expires_at_the_ordinary_call_deadline() {
    use crate::http_transport::deadline_fixture::{enable, TICK};
    use std::time::{Duration, Instant};

    enable();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (finished, done) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(request.url().starts_with("/api/v1/client/replay?"));
        done.recv_timeout(TICK * 20).unwrap();
        drop(request);
    });
    let start = Instant::now();
    let error = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap_err();
    let elapsed = start.elapsed();
    finished.send(()).unwrap();
    peer.join().unwrap();
    assert!(error.is::<crate::transport::ConnectionFault>(), "{error:#}");
    assert!(error.to_string().contains("timed out"), "{error:#}");
    assert!((TICK * 10..TICK * 20).contains(&elapsed), "{elapsed:?}");
}

#[test]
fn foreground_wait_follows_short_replays_and_renews_past_twelve_seconds() {
    use crate::http_transport::deadline_fixture::{enable, TICK};
    use std::time::{Duration, Instant};

    enable();
    std::env::set_var("WRQ_POLL_MS", "10");
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let peer = std::thread::spawn(move || {
        let mut polls = 0;
        let mut renewals = 0;
        let mut job = job_with("Running", &serde_json::Value::Null);
        loop {
            let Some(request) = server.recv_timeout(Duration::from_millis(500)).unwrap() else {
                break (polls, renewals);
            };
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
                continue;
            }
            assert!(request.url().starts_with("/api/v1/client/replay?"));
            assert!(request.url().contains(&format!("seq={polls}&")));
            polls += 1;
            wrq_runner::clock::sleep_blocking(TICK);
            let ended = polls == 13;
            if ended {
                job.outcome = Some(wrq_runner::Outcome::Passed);
            }
            let reply = serde_json::json!({
                "next":{"seq":polls,"offset":0}, "text":"line\n", "stream":"stdout",
                "service":null, "gap":false, "ended":ended, "exit_code":ended.then_some(0),
                "phase":"running", "more":!ended, "wait_job":{"main_service":null,"job":job}
            });
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    reply.to_string(),
                ))
                .unwrap();
        }
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/work".into());
    let mut out = Vec::new();
    let start = Instant::now();
    let code = crate::client::http_wait_with_lease(
        &base,
        "job",
        true,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
        Some(&request),
    )
    .unwrap();
    assert!(start.elapsed() >= TICK * 12);
    assert_eq!(code, Some(0));
    assert_eq!(out, b"line\n".repeat(13));
    let (polls, renewals) = peer.join().unwrap();
    assert_eq!(polls, 13);
    assert!(renewals >= 2);
}

fn http_config(base: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    config
}

fn ended_job_fixture(
    server: &wrq_runner::test_http::Server,
    id: &str,
    outcome: wrq_runner::Outcome,
) {
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.id = id.into();
    job.outcome = Some(outcome);
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    for _ in 0..2 {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        request
            .respond(wrq_runner::test_http::Response::from_string(body.clone()))
            .unwrap();
    }
}

#[test]
fn progress_read_503_retries_over_http() {
    use std::time::{Duration, Instant};
    struct Clock {
        start: Instant,
        elapsed: Duration,
    }
    impl crate::follow::Sleeper for Clock {
        fn now(&self) -> Instant {
            self.start + self.elapsed
        }
        fn sleep(&mut self, duration: Duration) {
            self.elapsed += duration;
        }
    }
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with(
            "Queued",
            &serde_json::json!({"position":2,"waiting_for":"cpus","tla":null}),
        )],
        truncated: true,
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        for (path, status, body) in [
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 503, "unavailable".into()),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 503, "unavailable".into()),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 200, body.clone()), ("/status", 200, body),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#.to_owned()),
        ] {
            let req = server.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
            assert!(req.url().contains(path), "{}", req.url());
            req.respond(wrq_runner::test_http::Response::from_string(body).with_status_code(status)).unwrap();
        }
    });
    let mut client = crate::client::FirstReplay {
        first: None,
        client: crate::follow::HttpReplay::new(base, Duration::from_secs(1)),
        lease: None,
    };
    let mut clock = Clock {
        start: Instant::now(),
        elapsed: Duration::ZERO,
    };
    let mut err = Vec::new();
    let code = crate::follow::follow_job(
        &mut client,
        "abc",
        crate::follow::Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &std::sync::atomic::AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8(err).unwrap().contains("queued"));
    thread.join().unwrap();
}

#[test]
fn http_wait_does_not_report_running_progress_after_queued_replay() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with("Running", &serde_json::json!({}))],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#)).unwrap();
        for _ in 0..2 {
            server
                .recv()
                .unwrap()
                .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                .unwrap();
        }
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0,"phase":"ended","more":false}"#)).unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Passed);
    });
    let mut err = Vec::new();
    crate::client::http_wait(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut err,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert!(!String::from_utf8(err).unwrap().contains("running"));
    thread.join().unwrap();
}

#[test]
fn http_wait_reports_progress_on_the_configured_interval() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut job = job_with(
        "Queued",
        &serde_json::json!({"position":2,"waiting_for":"cpus","tla":null}),
    );
    job.main_service = Some(String::new());
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued"}"#)).unwrap();
        let listing = server.recv().unwrap();
        assert!(listing.url().contains("/ls?"));
        listing
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Passed);
    });
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(0)
    );
    std::env::remove_var("WRQ_PROGRESS_SECS");
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.contains("wrq: job abc queued, position 2; waiting for cpus\n"),
        "{err}"
    );
    thread.join().unwrap();
}

#[test]
fn http_wait_reports_the_exec_outcome_for_success_and_failure() {
    let timeout = "docker volume inspect wrq-74b03587: still running after 10s";
    for (outcome, code, named_timeout) in [
        (wrq_runner::Outcome::Passed, 0, None),
        (wrq_runner::Outcome::Failed(7), 7, None),
        (
            wrq_runner::Outcome::Error(timeout.into()),
            70,
            Some(timeout),
        ),
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let config = tempfile::tempdir_in("../../tmp").unwrap();
        std::fs::create_dir(config.path().join("wrq")).unwrap();
        std::fs::write(
            config.path().join("wrq/config.toml"),
            format!("url = {base:?}\n"),
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", config.path());
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(outcome.clone());
        let explanation = named_timeout.map_or_else(
            || crate::client::job_explanation(&job, &outcome),
            |timeout| format!("error: {timeout}"),
        );
        let expected = format!("wrq: job abc {explanation}\n");
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        };
        let body = serde_json::to_string(&response).unwrap();
        let thread = std::thread::spawn(move || {
            let first = server
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap()
                .unwrap();
            first.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":2,"offset":0}},"text":"same\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":{code}}}"#))).unwrap();
            for _ in 0..2 {
                let request = server
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .unwrap()
                    .unwrap();
                request
                    .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                    .unwrap();
            }
        });
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            crate::client::http_wait(
                &base,
                "abc",
                true,
                &mut out,
                &mut err,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
            Some(code)
        );
        assert_eq!(out, b"same\n");
        assert_eq!(err, expected.as_bytes());
        thread.join().unwrap();
        std::env::remove_var("XDG_CONFIG_HOME");
    }
}

#[test]
fn http_wait_keeps_exit_code_when_final_job_is_unavailable() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        server
            .recv()
            .unwrap()
            .respond(
                wrq_runner::test_http::Response::from_string("not found").with_status_code(404),
            )
            .unwrap();
    });
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(7)
    );
    assert_eq!(err, b"wrq: job abc: outcome unavailable\n");
    thread.join().unwrap();
}

#[test]
fn a_wait_of_a_finished_job_makes_at_most_n_requests() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.id = "job".into();
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let wait_job = serde_json::to_value(&job).unwrap();
    let body = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let mut requests = Vec::new();
        while let Some(request) = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
        {
            let start = std::time::Instant::now();
            let method = request.method().to_string();
            let path = request.url().to_owned();
            let response = if path.starts_with("/api/v1/client/replay?") {
                serde_json::json!({"next":{"seq":1,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"wait_job":{"main_service":null,"job":wait_job}}).to_string()
            } else {
                body.clone()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(response))
                .unwrap();
            requests.push((method, path, start.elapsed()));
        }
        requests
    });
    let code = crate::client::http_wait(
        &base,
        "job",
        false,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(code, Some(0));
    let requests = thread.join().unwrap();
    assert!(requests.len() <= 1, "requests: {requests:?}");
}

#[test]
fn replay_job_filters_sidecars_before_ending() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let thread = std::thread::spawn(move || {
        let first = serde_json::json!({"next":{"seq":2,"offset":0},"text":"sidecar\n","stream":"stdout","service":"db","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":"job","job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                first.to_string(),
            ))
            .unwrap();
        let second = serde_json::json!({"next":{"seq":3,"offset":0},"text":"main\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"wait_job":{"main_service":"job","job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                second.to_string(),
            ))
            .unwrap();
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(0)
    );
    assert_eq!(out, b"main\n");
    assert_eq!(err, b"wrq: job abc passed (exit 0)\n");
    thread.join().unwrap();
}

#[test]
fn replay_uses_final_job_details_if_outcome_changes() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let thread = std::thread::spawn(move || {
        let first = serde_json::json!({"next":{"seq":1,"offset":0},"text":"first\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":null,"job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                first.to_string(),
            ))
            .unwrap();
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let last = serde_json::json!({"next":{"seq":2,"offset":0},"text":"last\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":23,"wait_job":{"main_service":null,"job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                last.to_string(),
            ))
            .unwrap();
    });
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(23)
    );
    assert_eq!(err, b"wrq: job abc failed (exit 23)\n");
    thread.join().unwrap();
}

#[test]
fn old_replay_response_falls_back_to_three_requests() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        assert!(req.url().contains("/replay?"));
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":23}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(23));
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "job",
            false,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(23)
    );
    assert_eq!(out, b"out\n");
    assert_eq!(err, b"wrq: job job failed (exit 23)\n");
    thread.join().unwrap();
}

#[test]
fn wait_dispatch_uses_generated_http_route() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let req = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/api/v1/client/replay?id=job&seq=0&offset=0");
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(7));
    assert_eq!(out, b"out\n");
    thread.join().unwrap();
}

#[test]
fn transient_initial_http_failure_is_retried() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let first = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        first
            .respond(
                wrq_runner::test_http::Response::from_string("unavailable").with_status_code(503),
            )
            .unwrap();
        let second = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        second.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Passed);
    });
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(0));
    thread.join().unwrap();
}

#[test]
fn http_wait_reconnects_at_the_last_cursor_and_reports_gap() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        for (url, body, status) in [
            (
                "seq=0&offset=0",
                r#"{"next":{"seq":2,"offset":0},"text":"first\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            ("seq=2&offset=0", "unavailable", 503),
            (
                "seq=2&offset=0",
                r#"{"next":{"seq":5,"offset":0},"text":"last\n","stream":"stdout","service":"job","gap":true,"ended":true,"exit_code":7}"#,
                200,
            ),
        ] {
            let request = server.recv().unwrap();
            assert!(request.url().contains(url));
            request
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "job",
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(7)
    );
    assert_eq!(out, b"first\nlast\n");
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("wrq: output omitted by retention"));
    thread.join().unwrap();
}

#[test]
fn interrupted_http_wait_stops_before_connecting() {
    let result = crate::client::http_wait(
        "http://127.0.0.1:1",
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(true),
    )
    .unwrap();
    assert_eq!(result, Some(130));
}

#[test]
fn unavailable_http_wait_requests_exec_fallback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, None);
}

#[test]
fn wait_dispatches_http_with_configured_url() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        assert!(req.url().starts_with("/api/v1/client/replay?"));
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let code = crate::client::wait(
        "job",
        None,
        true,
        &mut out,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(code, 7);
    assert_eq!(out, b"hello\n");
    std::env::remove_var("XDG_CONFIG_HOME");
    thread.join().unwrap();
}

#[test]
fn wait_never_calls_the_worktree_status_when_the_summary_has_a_main_service() {
    let mut job = job_with("Running", &serde_json::Value::Null);
    job.main_service = Some("job".into());
    let listed = job.clone();
    let result = crate::client::http_job_with("abc", |request| {
        assert_eq!(request.verb, "ls");
        Ok(wrq_coordinator::Response {
            jobs: vec![listed.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(main_service(&result).as_deref(), Some("job"));
}

#[test]
fn wait_for_a_job_omitted_from_a_truncated_status_replays_it_through_the_single_job_lookup() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.main_service = Some("job".into());
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let body = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let replay = server.recv().unwrap();
        assert!(replay.url().contains("/replay?"));
        replay.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        let ls = server.recv().unwrap();
        assert!(ls.url().contains("/ls?"));
        ls.respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    let mut out = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut out,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(0)
    );
    assert_eq!(out, b"out\n");
    thread.join().unwrap();
    std::env::remove_var("XDG_CONFIG_HOME");
}

#[test]
fn wait_falls_back_to_the_status_lookup_for_an_older_coordinator() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut calls = Vec::new();
    let result = crate::client::http_job_with("abc", |request| {
        calls.push(request.verb.clone());
        Ok(wrq_coordinator::Response {
            jobs: vec![job.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(calls, ["ls", "status"]);
    assert_eq!(result.id, "abc");
}

#[test]
fn wait_with_an_empty_main_service_filters_no_sidecars() {
    let mut job = job_with("Running", &serde_json::Value::Null);
    job.main_service = Some(String::new());
    let result = crate::client::http_job_with("abc", |_| {
        Ok(wrq_coordinator::Response {
            jobs: vec![job.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(main_service(&result), None);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let lines = vec![LogLine {
        sequence: 1,
        timestamp_ms: 0,
        stream: Stream::Stdout,
        service: "db".into(),
        text: "sidecar".into(),
        newline: true,
    }];
    replay(lines, main_service(&result).as_deref(), &mut out, &mut err).unwrap();
    assert_eq!(out, b"sidecar\n");
}

#[test]
fn http_wait_reads_job_details_for_default_service_filter() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with("Running", &serde_json::Value::Null)],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        let first = server.recv().unwrap();
        assert!(first.url().contains("/replay?"));
        first.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        let ls = server.recv().unwrap();
        assert!(ls.url().contains("/ls?"));
        ls.respond(wrq_runner::test_http::Response::from_string(body.clone()))
            .unwrap();
        let status = server.recv().unwrap();
        assert!(status.url().contains("/status?"));
        status
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let result = crate::client::http_wait(
        &base,
        "abc",
        false,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(7));
    assert_eq!(out, b"out\n");
    std::env::remove_var("XDG_CONFIG_HOME");
    thread.join().unwrap();
}

#[test]
fn wait_http_and_exec_return_same_output_and_exit_code() {
    for outcome in [
        wrq_runner::Outcome::Passed,
        wrq_runner::Outcome::Failed(23),
        wrq_runner::Outcome::Cancelled,
    ] {
        compare_http_and_exec(&outcome);
    }
}

fn compare_http_and_exec(outcome: &wrq_runner::Outcome) {
    use std::os::unix::fs::PermissionsExt;
    let _fake = super::vm_stub::VmExecStub::on_path();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let code = outcome.exit_code();
    let mut replay_job = job_with("Ended", &serde_json::Value::Null);
    replay_job.outcome = Some(outcome.clone());
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        let body = serde_json::json!({"next":{"seq":2,"offset":0},"text":"same\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":null,"job":replay_job}});
        req.respond(wrq_runner::test_http::Response::from_string(
            body.to_string(),
        ))
        .unwrap();
        let req = server.recv().unwrap();
        let body = serde_json::json!({"next":{"seq":3,"offset":0},"text":"err\n","stream":"stderr","service":"job","gap":false,"ended":true,"exit_code":code,"wait_job":{"main_service":null,"job":replay_job}});
        req.respond(wrq_runner::test_http::Response::from_string(
            body.to_string(),
        ))
        .unwrap();
    });
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(root.path().join("wrq")).unwrap();
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(outcome.clone());
    let explanation = format!(
        "wrq: job abc {}\n",
        crate::client::job_explanation(&job, outcome)
    );
    let line = LogLine {
        sequence: 1,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stdout,
        text: "same".into(),
    };
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        logs: vec![
            line,
            LogLine {
                sequence: 2,
                newline: true,
                timestamp_ms: 0,
                service: "job".into(),
                stream: Stream::Stderr,
                text: "err".into(),
            },
        ],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let executable = bin.join("docker");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    let config = root.path().join("wrq/config.toml");
    let mut outputs = Vec::new();
    for text in [format!("url = {base:?}\n"), String::new()] {
        std::fs::write(&config, text).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crate::client::wait_with_err(
            "abc",
            None,
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        outputs.push((code, out, err));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(
        outputs[0],
        (
            u8::try_from(code).unwrap(),
            b"same\n".to_vec(),
            format!("err\n{explanation}").into_bytes()
        )
    );
    thread.join().unwrap();
}

#[test]
fn an_interrupted_run_cancels_its_own_job_over_exec() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root_path)
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root_path).unwrap();
    std::fs::create_dir(root_path.join("wrq")).unwrap();
    std::fs::write(root_path.join("wrq/config.toml"), "").unwrap();
    let response = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "cancel", &response);
    std::env::set_var("XDG_CONFIG_HOME", &root_path);
    let result = crate::client::wait_with_err(
        "submitted-job",
        Some("secret".into()),
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(true),
    );
    std::env::set_current_dir(previous).unwrap();
    assert_eq!(result.unwrap(), 130);
    let requests: Vec<serde_json::Value> = fake
        .vm_requests()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["verb"], "cancel");
    assert_eq!(requests[0]["id"], "submitted-job");
}

#[test]
fn wait_without_url_or_with_foreground_lease_uses_exec() {
    use std::os::unix::fs::PermissionsExt;
    let _fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root_path)
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root_path).unwrap();
    let bin = root_path.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(root_path.join("wrq")).unwrap();
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Failed(7));
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let executable = bin.join("docker");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    std::env::set_var("PATH", path);
    std::env::set_var("XDG_CONFIG_HOME", &root_path);
    for (config, lease) in [
        ("", None),
        ("url = 'http://127.0.0.1:1'\n", None),
        ("url = 'http://127.0.0.1:1'\n", Some("lease".into())),
    ] {
        std::fs::write(root_path.join("wrq/config.toml"), config).unwrap();
        let code = crate::client::wait(
            "abc",
            lease,
            true,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(code, 7);
    }
    std::env::set_current_dir(previous).unwrap();
}

#[test]
fn foreground_replay_details_avoid_job_reads() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let thread = std::thread::spawn(move || {
        let mut renewals = 0;
        let mut job = job_with("Running", &serde_json::Value::Null);
        loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(
                    request.url().starts_with("/api/v1/client/replay?"),
                    "{}",
                    request.url()
                );
                let ended = renewals >= 2;
                if ended {
                    job.outcome = Some(wrq_runner::Outcome::Failed(23));
                }
                let body = serde_json::json!({"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":ended,"exit_code":if ended {Some(23)} else {None},"wait_job":{"main_service":null,"job":job}});
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        body.to_string(),
                    ))
                    .unwrap();
                if ended {
                    break;
                }
            }
        }
        while let Some(request) = server
            .recv_timeout(std::time::Duration::from_millis(100))
            .unwrap()
        {
            assert!(
                request.url().starts_with("/api/v1/client/lease?"),
                "{}",
                request.url()
            );
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    r#"{"renewed":true}"#,
                ))
                .unwrap();
        }
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            false,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request)
        )
        .unwrap(),
        Some(23)
    );
    assert!(String::from_utf8(err).unwrap().contains("failed (exit 23)"));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_renews_until_job_ends() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let thread = std::thread::spawn(move || {
        let mut renewals = 0;
        loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                assert!(request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-Wrq-Lease") && h.value.as_str() == "secret"));
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(request.url().starts_with("/api/v1/client/replay?"));
                let ended = renewals >= 2;
                request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":0,"offset":0}},"text":"","stream":null,"service":null,"gap":false,"ended":{ended},"exit_code":{}}}"#, if ended { "23" } else { "null" }))).unwrap();
                if ended {
                    break;
                }
            }
        }
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let body = serde_json::to_string(&wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        let mut details = 0;
        while details < 2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                details += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                    .unwrap();
            }
        }
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(30))
            .unwrap()
            .is_none());
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request)
        )
        .unwrap(),
        Some(23)
    );
    assert!(String::from_utf8(err).unwrap().contains("failed (exit 23)"));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_matches_exec_output_for_failure_and_cancellation() {
    for outcome in [
        wrq_runner::Outcome::Failed(23),
        wrq_runner::Outcome::Cancelled,
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let _config = http_config(&base);
        std::env::set_var("WRQ_POLL_MS", "10");
        let code = outcome.exit_code();
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(outcome.clone());
        let explanation = format!(
            "wrq: job abc {}\n",
            crate::client::job_explanation(&job, &outcome)
        );
        let body = serde_json::to_string(&wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        let thread = std::thread::spawn(move || {
            let mut replay = 0;
            let mut details = 0;
            while details < 2 {
                let request = server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                let path = request.url().to_owned();
                if path.starts_with("/api/v1/client/lease?") {
                    request
                        .respond(wrq_runner::test_http::Response::from_string(
                            r#"{"renewed":true}"#,
                        ))
                        .unwrap();
                } else if path.starts_with("/api/v1/client/replay?") {
                    replay += 1;
                    let (text, stream, service) = match replay {
                        1 => ("out\\n", "stdout", "job"),
                        2 => ("err\\n", "stderr", "job"),
                        _ => ("side\\n", "stdout", "db"),
                    };
                    let ended = replay == 3;
                    request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":{},"offset":0}},"text":"{text}","stream":"{stream}","service":"{service}","gap":false,"ended":{ended},"exit_code":{}}}"#, replay + 1, if ended { code.to_string() } else { "null".into() }))).unwrap();
                } else {
                    details += 1;
                    request
                        .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                        .unwrap();
                }
            }
        });
        let mut request = wrq_coordinator::Request::new("wait");
        request.lease = Some("secret".into());
        request.worktree = Some("/a".into());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let actual = crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request),
        )
        .unwrap();
        assert_eq!(actual, Some(u8::try_from(code).unwrap()));
        let lines = [
            (Stream::Stdout, "job", "out"),
            (Stream::Stderr, "job", "err"),
            (Stream::Stdout, "db", "side"),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (stream, service, text))| LogLine {
            sequence: u64::try_from(index + 1).unwrap(),
            newline: true,
            timestamp_ms: 0,
            service: service.into(),
            stream,
            text: text.into(),
        })
        .collect();
        let mut exec_out = Vec::new();
        let mut exec_err = Vec::new();
        crate::client::replay(lines, None, &mut exec_out, &mut exec_err).unwrap();
        exec_err.extend_from_slice(explanation.as_bytes());
        assert_eq!((out, err), (exec_out, exec_err));
        thread.join().unwrap();
    }
    std::env::remove_var("WRQ_POLL_MS");
}

#[test]
fn interrupted_foreground_http_wait_cancels_the_job() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let response = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/cancel");
        request
            .respond(wrq_runner::test_http::Response::from_string(response))
            .unwrap();
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(true),
            Some(&request)
        )
        .unwrap(),
        Some(130)
    );
    std::env::set_current_dir(previous).unwrap();
    thread.join().unwrap();
}

// r[verify client.foreground-lease]
#[test]
fn an_interrupted_run_cancels_its_own_job_over_http() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        let mut cancels = 0;
        loop {
            let timeout = if cancels == 0 {
                std::time::Duration::from_secs(2)
            } else {
                std::time::Duration::from_millis(100)
            };
            let Some(mut request) = server.recv_timeout(timeout).unwrap() else {
                break;
            };
            if request.url().starts_with("/api/v1/client/replay?") {
                flag.store(true, Ordering::Relaxed);
                request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
            } else if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert_eq!(request.url(), "/api/v1/client/cancel");
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert_eq!(body["id"], "submitted-job");
                cancels += 1;
                let response = serde_json::to_string(&wrq_coordinator::Response {
                    version: wrq_core::PROTOCOL_VERSION,
                    ..Default::default()
                })
                .unwrap();
                request
                    .respond(wrq_runner::test_http::Response::from_string(response))
                    .unwrap();
            }
        }
        cancels
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let result = crate::client::http_wait_with_lease(
        &base,
        "submitted-job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Some(&request),
    );
    std::env::set_current_dir(previous).unwrap();
    assert_eq!(result.unwrap(), Some(130));
    assert_eq!(thread.join().unwrap(), 1);
}

#[test]
fn finished_http_wait_returns_outcome_when_interrupted_at_completion() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        let mut replay = 0;
        let mut details = 0;
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let body = serde_json::to_string(&wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        while details < 2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/replay?") {
                replay += 1;
                let ended = replay >= 2;
                if ended {
                    flag.store(true, Ordering::Relaxed);
                }
                request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":0,"offset":0}},"text":"","stream":null,"service":null,"gap":false,"ended":{ended},"exit_code":{}}}"#, if ended { "23" } else { "null" }))).unwrap();
            } else if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(!request.url().contains("cancel"));
                details += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                    .unwrap();
            }
        }
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let result = crate::client::http_wait_with_lease(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Some(&request),
    )
    .unwrap();
    assert_eq!(result, Some(23));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn lease_failure_display_preserves_the_diagnostic() {
    let failure = crate::client::LeaseFailure(anyhow::anyhow!("lease lost"));
    assert_eq!(failure.to_string(), "lease lost");
}

#[test]
fn foreground_http_wait_reports_exhausted_lease_reconnect() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::env::set_var("WRQ_POLL_MS", "10");
    std::env::set_var("WRQ_RECONNECT_SECS", "1");
    let thread = std::thread::spawn(move || {
        let mut lease_failed = false;
        let mut replays = 0;
        loop {
            let Some(request) = server
                .recv_timeout(std::time::Duration::from_millis(300))
                .unwrap()
            else {
                break;
            };
            if request.url().starts_with("/api/v1/client/lease?") {
                lease_failed = true;
                request
                    .respond(
                        wrq_runner::test_http::Response::from_string("unavailable")
                            .with_status_code(503),
                    )
                    .unwrap();
            } else {
                replays += 1;
                if replays > 160 {
                    request
                        .respond(
                            wrq_runner::test_http::Response::from_string("unexpected retry")
                                .with_status_code(400),
                        )
                        .unwrap();
                    break;
                }
                request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
            }
        }
        assert!(lease_failed);
    });
    let mut request = wrq_coordinator::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let error = crate::client::http_wait_with_lease(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
        Some(&request),
    )
    .unwrap_err();
    assert!(error.is::<crate::transport::ConnectionFault>(), "{error}");
    assert!(error.to_string().contains("gave up after waiting 1 s"));
    std::env::remove_var("WRQ_POLL_MS");
    std::env::remove_var("WRQ_RECONNECT_SECS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_stops_on_lease_refusal() {
    for status in [404, 409] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        std::env::set_var("WRQ_POLL_MS", "10");
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            code: 64,
            error: Some("foreground lease does not match".into()),
            ..Default::default()
        };
        let body = serde_json::to_string(&response).unwrap();
        let thread = std::thread::spawn(move || loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(
                        wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                    )
                    .unwrap();
                break;
            }
            request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
        });
        let mut request = wrq_coordinator::Request::new("wait");
        request.lease = Some("secret".into());
        request.worktree = Some("/a".into());
        let error = crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "foreground lease does not match");
        assert_eq!(
            error
                .downcast_ref::<crate::transport::RemoteFault>()
                .unwrap()
                .code,
            64
        );
        thread.join().unwrap();
    }
    std::env::remove_var("WRQ_POLL_MS");
}

#[test]
fn paused_replacement_cli_uses_only_id_size_and_scope() {
    let run = crate::cli::parse(["wrq", "run", "--from", "abc", "--size", "small"])
        .unwrap()
        .0;
    assert_eq!(
        crate::cli::run(&run, &mut Vec::new()),
        std::process::ExitCode::from(2)
    );
    let command = crate::cli::parse(["wrq", "submit", "--from", "abc", "--size", "small"])
        .unwrap()
        .0;
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let mut job = job_with("Queued", &serde_json::Value::Null);
    job.id = "abc".into();
    let reply = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.method(), &wrq_runner::test_http::Method::Post);
        assert!(request.url().starts_with("/api/v1/client/submit-from?"));
        assert!(request.url().contains("id=abc"));
        assert!(request.url().contains("size=small"));
        assert!(request.url().contains("worktree="));
        request
            .respond(wrq_runner::test_http::Response::from_string(reply))
            .unwrap();
    });
    let mut out = Vec::new();
    let result = crate::cli::run(&command, &mut out);
    std::env::set_current_dir(previous).unwrap();
    thread.join().unwrap();
    assert_eq!(result, std::process::ExitCode::SUCCESS);
    assert_eq!(out, b"abc\n");
}

#[test]
fn foreground_run_uses_http_when_configured() {
    assert!(crate::client::http_wait_allowed("http://runner"));
    assert!(!crate::client::http_wait_allowed(""));
}

#[test]
fn foreground_wait_request_carries_worktree_and_plain_wait_does_not() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let request = crate::client::wait_request("job", Some("lease".into()), &root).unwrap();
    assert_eq!(request.worktree.as_deref(), root.to_str());
    assert_eq!(request.lease.as_deref(), Some("lease"));
    let plain = crate::client::wait_request("job", None, &root).unwrap();
    assert!(plain.worktree.is_none());
    assert!(plain.lease.is_none());
}

#[test]
fn status_shows_the_observed_forgejo_refusal() {
    assert_eq!(
        crate::client::forgejo_note(
            "HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
        ),
        "wrq: forgejo: HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
    );
}

#[test]
fn status_and_ls_show_forgejo_source_and_pending_fallback() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.id = "ci-12345678".into();
    job.name = "gate".into();
    job.forgejo = Some(wrq_coordinator::ForgejoSource {
        forge_name: None,
        forge: "forgejo".into(),
        repo_id: 2,
        run_id: 99,
        project: "sergey/ruex".into(),
        commit: Some("3a4b5c6d".into()),
        run: Some(2739),
        r#ref: Some("main".into()),
        branch: None,
        branch_checked: false,
        run_url: None,
        title: None,
        workflow_id: None,
        actor: Some("pusher".into()),
        event: Some("push".into()),
        resolved_repository: true,
    });
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text,
        "ci-12345678 gate Queued forgejo sergey/ruex @ 3a4b5c6d · run 2739 (main) · actor pusher · event push\n"
    );
    let source = job.forgejo.as_mut().unwrap();
    source.forge_name = Some("internal".into());
    source.project = "repo-2".into();
    source.commit = None;
    source.run = None;
    source.r#ref = None;
    source.resolved_repository = false;
    source.actor = None;
    source.event = None;
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("forgejo internal: repo-2 · actor (unverified) · event (unknown)"));
}

#[test]
fn status_shows_the_recorded_owner() {
    let mut job = job_with("Running", &serde_json::json!(null));
    job.source.owner = Some("guest".into());
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("owner=\"guest\""));
}

#[test]
fn ended_status_and_ls_show_written_bytes() {
    for (bytes, text) in [
        (Some(1_610_612_736), "1.5 GiB"),
        (Some(0), "0 B"),
        (None, "unknown"),
    ] {
        let mut job = job_with("Ended", &serde_json::json!(null));
        job.written_bytes = bytes;
        for full in [false, true] {
            let mut out = Vec::new();
            write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("abc model Ended test /a written {text}\n")
            );
        }
        let value = serde_json::to_value(&job).unwrap();
        assert_eq!(
            value
                .get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            bytes
        );
    }
    let job = job_with("Running", &serde_json::json!(null));
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("written unknown"));
}

#[test]
fn stale_cpu_reading_is_unavailable_in_status_text_and_json() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["meter"]["used_at_ms"] = 10_000.into();
    let stale: wrq_coordinator::Job = serde_json::from_value(value.clone()).unwrap();
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("meter");
    let missing: wrq_coordinator::Job = serde_json::from_value(missing).unwrap();
    value["meter"]["used_at_ms"] = serde_json::json!(u64::try_from(
        std::time::UNIX_EPOCH.elapsed().unwrap().as_millis()
    )
    .unwrap());
    let fresh: wrq_coordinator::Job = serde_json::from_value(value.clone()).unwrap();
    value["attempt"] = serde_json::json!({"last_output_ms":null});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let mut partial: wrq_coordinator::Job =
        serde_json::from_value(response["jobs"][0].clone()).unwrap();
    let usage = &mut partial.attempt.as_mut().unwrap().usage;
    usage.cpu_reading_partial = true;
    usage.cpu_reading_reason =
        Some("container workflow has no CPU rate: CPU counter unavailable".into());
    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&stale), false, true, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("CPU: no reading, last "), "{text}");
    assert!(text.contains(" s ago"), "{text}");

    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&partial), false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("CPU: partial reading: container workflow"));

    let mut missed = partial.clone();
    let usage = &mut missed.attempt.as_mut().unwrap().usage;
    usage.cpu_reading_partial = false;
    usage.cpu_reading_reason = Some("read timed out".into());
    let mut out = Vec::new();
    write_jobs_detail(std::slice::from_ref(&missed), false, true, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        text.contains("read timed out") && !text.contains("no reading"),
        "{text}"
    );

    let mut out = Vec::new();
    write_jobs_detail(
        &[stale, fresh, missing, partial, missed],
        true,
        true,
        &mut out,
    )
    .unwrap();
    let values: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert!(values[0].get("meter").is_none(), "{values}");
    assert_eq!(
        values[0]["cpu_reading_reason"],
        "sampler has not reported a recent reading"
    );
    assert!(values[0]["cpu_reading_age_s"].as_u64().unwrap() > 40);
    assert!(values[1]["meter"]["used_at_ms"].as_u64().unwrap() > 0);
    assert!(values[2].get("meter").is_none());
    assert!(values[2].get("cpu_reading_age_s").is_none());
    assert_eq!(values[3]["cpu_reading_partial"], true);
    assert!(values[3].get("meter").is_some());
    assert!(values[4].get("meter").is_some());
    serde_json::from_slice::<Vec<wrq_coordinator::Job>>(&out).unwrap();
}

#[test]
fn running_status_and_ls_show_scratch_directory() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["attempt"] = serde_json::json!({"last_output_ms": null, "scratch_dir": "/srv/ci/scratch/instance/project/job"});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let job: wrq_coordinator::Job = serde_json::from_value(response["jobs"][0].clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("scratch=/srv/ci/scratch/instance/project/job"));
    }
    let mut without = job;
    without.attempt.as_mut().unwrap().scratch_dir = None;
    let mut out = Vec::new();
    write_jobs_detail(&[without], false, false, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("scratch="));
}

#[test]
fn running_status_and_ls_show_live_written_bytes() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["attempt"] = serde_json::json!({"last_output_ms": null, "written_bytes": 104_857_600});
    let mut response = serde_json::json!({"jobs":[value]});
    crate::http_reads::expand_listing(&mut response);
    let job: wrq_coordinator::Job = serde_json::from_value(response["jobs"][0].clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains("written 100 MiB"));
    }
    assert_eq!(
        serde_json::to_value(job).unwrap()["attempt"]["usage"]["written_bytes"],
        104_857_600
    );
}

#[test]
fn ls_waiting_sentence_comes_from_server() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.waiting = Some(vec![wrq_coordinator::ClientWaiting {
        host: "pve".into(),
        numbers: None,
        short: "needs 8 CPUs; 0 free of 16 general; — no cap".into(),
        full: "full sentence".into(),
        truncated: false,
    }]);
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - pve: full sentence\n"
    );
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - pve: full sentence\n"
    );
}

#[test]
fn client_shows_compact_queue_reason_once() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    let reason = "reserving: needs 8, best pool has 7.8 CPUs (tests pool)";
    job.progress = Some(wrq_coordinator::Progress {
        position: Some(1),
        waiting_for: Some(format!("{reason} on pve")),
        ..Default::default()
    });
    job.waiting = Some(vec![wrq_coordinator::ClientWaiting {
        host: "pve".into(),
        numbers: None,
        short: reason.into(),
        full: format!("#1 of 2; {reason}"),
        truncated: false,
    }]);
    let output = |job: &wrq_coordinator::Job| {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(job), false, true, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    let out = output(&job);
    assert_eq!(out.matches(reason).count(), 1, "{out}");

    let second = "needs 8, best pool has 5.5 CPUs (lent pool); lent pool: settling";
    job.waiting
        .as_mut()
        .unwrap()
        .push(wrq_coordinator::ClientWaiting {
            host: "second".into(),
            full: format!("#1 of 2; {second}"),
            short: second.into(),
            numbers: None,
            truncated: false,
        });
    let both = format!("{reason} on pve; {second} on second");
    job.progress.as_mut().unwrap().waiting_for = Some(both.clone());
    let out = output(&job);
    assert_eq!(out.matches(reason).count(), 1, "{out}");
    assert_eq!(out.matches(second).count(), 1, "{out}");

    let note = "start not confirmed after 120 s";
    job.progress.as_mut().unwrap().waiting_for = Some(format!("{both}; {note}"));
    let out = output(&job);
    assert!(out.contains(note), "{out}");
    assert_eq!(out.matches(reason).count(), 1, "{out}");
    assert_eq!(out.matches(second).count(), 1, "{out}");

    let unmatched = "earlier queued job on pve";
    for tail in [String::new(), format!("; {note}")] {
        job.progress.as_mut().unwrap().waiting_for =
            Some(format!("{unmatched}; {second} on second{tail}"));
        let out = output(&job);
        assert!(out.contains(&format!("{unmatched}{tail} - pve:")), "{out}");
        assert_eq!(out.matches(second).count(), 1, "{out}");
    }
}

#[test]
fn client_waiting_history_overdue_and_truncation_are_rendered_verbatim() {
    let mut job = job_with("Queued", &serde_json::json!(null));
    job.waiting = Some(vec![wrq_coordinator::ClientWaiting { host: "pve".into(), numbers: None, short: "needs 8 CPUs; expected start in about 0s (estimate from the last 20 runs of gate: median 9m40s)".into(), full: "needs 8 CPUs; expected start in about 0s; the first is past its typical end by 5m10s".into(), truncated: true }]);
    job.waiting_truncated = true;
    let expected =
        "needs 8 CPUs; expected start in about 0s; the first is past its typical end by 5m10s";
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), format!("abc model Queued test /a - pve: {expected} [truncated] - waiting details truncated\n"));
    }
}

#[test]
fn privileged_status_names_services_in_text_and_json() {
    let mut job: wrq_coordinator::Job = serde_json::from_value(serde_json::json!({
        "id":"job-1", "name":"gate", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Queued", "outcome":null,
        "submitted_ms":0, "cpu_ids":[], "attempt":null, "fault":null, "lease_until":0
    }))
    .unwrap();
    for services in [vec![], vec!["job".to_owned(), "db".to_owned()]] {
        job.privileged_services = services.clone();
        let mut out = Vec::new();
        write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            if services.is_empty() {
                "job-1 gate Queued test /a\n"
            } else {
                "job-1 gate Queued test /a privileged=job,db\n"
            }
        );
        let mut out = Vec::new();
        write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(json[0]["privileged_services"], serde_json::json!(services));
    }
}

fn job_with(phase: &str, progress: &serde_json::Value) -> wrq_coordinator::Job {
    serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"model", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":phase, "outcome":null,
        "submitted_ms":0, "cpu_ids":[], "attempt":null, "fault":null, "lease_until":0,
        "progress":progress
    }))
    .unwrap()
}

#[test]
fn ls_shows_the_lines_of_the_current_attempt_for_a_multi_attempt_job() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempt_lines"] = serde_json::json!(42);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("attempt 2, running 20s (total 30s), 42 lines"));
}

#[test]
fn ls_shows_no_line_count_for_a_single_attempt_job() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_lines"] = serde_json::json!(42);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("lines"));
}

#[test]
fn an_old_coordinator_without_attempt_lines_shows_the_listing_as_before() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Ended test /a written unknown - attempt 2, running 20s (total 30s)\n"
    );
}

#[test]
fn a_job_with_three_attempts_shows_attempt_running_and_total() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30}
    ]);
    let job = serde_json::from_value(value).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out).unwrap();
        assert!(String::from_utf8(out)
            .unwrap()
            .contains("attempt 3, running 30s (total 1m00s)"));
    }
}

#[test]
fn a_running_attempt_adds_only_its_own_elapsed_time() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    value["attempt"] = serde_json::json!({
        "host":"pve", "started_ms":100_000, "ended_ms":null, "memory_limit":0,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0,"container_count":null},
        "last_output_ms":null, "steps":[], "diagnostics":[]
    });
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, 130_000).unwrap(),
        "attempt 3, running 30s (total 1m00s)"
    );
}

#[test]
fn resumed_legacy_job_marks_incomplete_total_unknown() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30}
    ]);
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, 130_000).unwrap(),
        "attempt 3, running 30s (total unknown)"
    );
}

#[test]
fn queued_resume_shows_new_attempt_without_counting_wait() {
    let mut value = serde_json::to_value(job_with("Queued", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    assert_eq!(
        attempt_timing(&job, 130_000).unwrap(),
        "attempt 3, running 0s (total 30s)"
    );
}

#[test]
fn a_job_with_one_attempt_shows_no_attempt_text() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("attempt"));
}

#[test]
fn the_wait_between_attempts_is_not_running_time() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(1);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":0,"ended_at":10000,"waited_s":100},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20,"started_at":110_000,"ended_at":130_000}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("attempt 2, running 20s (total 30s)"));
}

#[test]
fn an_old_attempt_row_without_times_shows_no_waited_line() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20}
    ]);
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "");
}

#[test]
fn status_with_a_job_id_shows_only_that_job_with_its_waited_lines() {
    let mut value = serde_json::to_value(job_with("Ended", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(2);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":10000},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":20,"started_at":70000,"ended_at":90000},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":30,"started_at":100_000}
    ]);
    let job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(request.url().contains("id=abc"));
        let mut other = job.clone();
        other.id = "other".into();
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job, other],
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let command = crate::cli::Command::Status(crate::cli::StatusArgs {
        id: Some("abc".into()),
        scope: crate::cli::Scope {
            all: true,
            json: false,
        },
        runner: false,
    });
    let mut out = Vec::new();
    crate::client::execute_with_stop(
        &command,
        &mut out,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    thread.join().unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("abc model"));
    assert!(!text.contains("other model"));
    assert!(text.ends_with("  waited 1m00s\n  waited 10s\n"));
}

#[test]
fn attempt_waits_cover_missing_gaps_and_a_live_successor() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::Value::Null)).unwrap();
    value["attempt_number"] = serde_json::json!(4);
    value["attempts"] = serde_json::json!([
        {"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":10000},
        {"attempt":1,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":20000,"ended_at":30000},
        {"attempt":2,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"ended_at":50000},
        {"attempt":3,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10,"started_at":40000,"ended_at":60000}
    ]);
    value["attempt"] = serde_json::json!({
        "host":"pve", "started_ms":80000, "ended_ms":null, "memory_limit":0,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0,"container_count":null},
        "last_output_ms":null, "steps":[], "diagnostics":[]
    });
    let mut job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "  waited 10s\n  waited 20s\n"
    );

    job.attempt_number = 3;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "  waited 10s\n");
    job.attempt_number = 4;
    job.attempts.last_mut().unwrap().ended_at = None;
    job.attempts[1].attempt = 7;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(out, Vec::<u8>::new());
    job.attempts.truncate(1);
    job.attempt_number = 0;
    let mut out = Vec::new();
    write_attempt_waits(&job, &mut out).unwrap();
    assert_eq!(out, Vec::<u8>::new());
}

#[test]
fn image_hygiene_output_shows_the_sweep_and_warning() {
    let mut report = wrq_core::ImageReport {
        count: 301,
        count_warn: 300,
        wrq_count: 123,
        total_bytes: 456,
        sweep_ms: 789,
        warn: true,
        dangling: Some(100),
        no_progress_passes: Some(3),
        kept: [("not managed by wrq".into(), 178)].into(),
        sweep_error: Some("sweep stopped".into()),
        ..Default::default()
    };
    let render = |report| {
        let mut out = Vec::new();
        crate::client::write_image_reports(&mut out, &[("pve".into(), report)].into()).unwrap();
        String::from_utf8(out).unwrap()
    };
    let text = render(report.clone());
    assert!(text.contains("pve images: 301 (123 wrq-produced), 456 bytes estimated"));
    assert!(text.contains("last sweep: 789 Unix ms; removed 0; sweep stopped"));
    assert!(text.contains("warning: image count 301 exceeds image_count_warn (300)"));
    assert!(text.contains("kept 178: not managed by wrq"));
    assert!(text.contains("dangling: 100"));
    assert!(text.contains("consecutive over-limit sweeps with no removals: 3"));
    report.count = 299;
    report.warn = false;
    assert!(!render(report).contains("warning"));
}

#[test]
fn image_hygiene_output_propagates_write_failures() {
    struct BrokenAfter(usize);
    impl std::io::Write for BrokenAfter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                Err(std::io::ErrorKind::BrokenPipe.into())
            } else {
                self.0 -= 1;
                Ok(bytes.len())
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let report = wrq_core::ImageReport {
        warn: true,
        sweep_error: Some("sweep stopped".into()),
        kept: [("used by a container".into(), 301)].into(),
        ..Default::default()
    };
    let reports = [("pve".into(), report)].into();
    for chunks in 0..100 {
        match crate::client::write_image_reports(&mut BrokenAfter(chunks), &reports) {
            Ok(()) => return,
            Err(error) => assert_eq!(
                error.downcast::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::BrokenPipe
            ),
        }
    }
    panic!("expected a complete report within 100 writes");
}

#[test]
fn status_without_a_job_id_lists_the_job_and_its_missing_cpu_reading() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n  CPU: no reading: not sampled yet\n"
    );
}

#[test]
fn status_and_ls_show_host_state_and_lost_contact_grace() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["host"] = serde_json::json!("pve");
    value["host_state"] = serde_json::json!("silent");
    value["contact"] = serde_json::json!({"LostContact":{"since_ms":1000}});
    value["grace_left_secs"] = serde_json::json!(42);
    let job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown host=pve (silent) lost contact (42s left)\n"
    );
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["host_state"], "silent");
    assert_eq!(json[0]["grace_left_secs"], 42);
}

fn eta_progress() -> serde_json::Value {
    serde_json::json!({"position":null, "waiting_for":null, "tla":{
        "depth":30, "generated":50_000_000_u64, "distinct":12_400_000_u64, "queue":900_000,
        "estimate":{"state":"eta", "eta_ms":540_000, "confidence":"firm"}}})
}

#[test]
fn status_shows_distinct_states_and_eta() {
    let job = job_with("Running", &eta_progress());
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, eta 9m\n"
    );
}

fn compared_progress(comparison: &serde_json::Value) -> serde_json::Value {
    let mut progress = eta_progress();
    progress["comparison"] = comparison.clone();
    progress
}

#[test]
fn status_shows_the_level_against_the_previous_run_and_the_estimate_from_earlier_runs() {
    let comparison = serde_json::json!({
        "depth":41, "running_ms":552_000,
        "previous":{"running_ms":425_000, "difference_ms":127_000, "percent":30, "coarse":false},
        "estimate":{"state":"eta", "runs":4, "eta_ms":{"mid":2_280_000, "half":360_000},
                    "peak_memory":null, "peak_disk":null, "coarse":false}});
    let job = job_with("Running", &compared_progress(&comparison));
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, level 41, 9m12s \
         (prev 7m05s, +30%), est 38m ±6m from 4 runs\n"
    );
    // `--json` carries the full comparison.
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"]["comparison"], comparison);
}

#[test]
fn status_without_a_comparable_run_says_there_is_no_estimate() {
    let comparison = serde_json::json!({
        "depth":41, "running_ms":552_000, "previous":null,
        "estimate":{"state":"withheld", "reason":"no_comparable_run"}});
    let job = job_with("Running", &compared_progress(&comparison));
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - 12.4M distinct states, \
         no estimate: no comparable complete run to estimate from\n"
    );
}

#[test]
fn status_shows_a_queued_jobs_position_and_what_it_waits_for() {
    let job = job_with(
        "Queued",
        &serde_json::json!({"position":2, "waiting_for":"CPUs", "tla":null}),
    );
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Queued test /a - position 2, waiting for CPUs\n"
    );
}

#[test]
fn json_carries_the_progress_numbers() {
    let job = job_with("Running", &eta_progress());
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"], eta_progress());
}

#[test]
fn status_and_ls_show_a_frozen_and_a_held_job() {
    let mut frozen = job_with("Running", &serde_json::json!(null));
    frozen.frozen = true;
    let mut held = job_with("Queued", &serde_json::json!(null));
    held.held = Some("nightly build".into());
    let mut unexplained = job_with("Queued", &serde_json::json!(null));
    unexplained.held = Some(String::new());
    let mut out = Vec::new();
    write_jobs(&[frozen.clone(), held, unexplained], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running frozen test /a written unknown\nabc model Queued held (nightly build) test /a\nabc model Queued held test /a\n"
    );
    let mut json = Vec::new();
    write_jobs(&[frozen], true, &mut json).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(json[0]["frozen"], true);
    assert_eq!(json[0]["held"], serde_json::Value::Null);
}

#[test]
fn json_carries_the_disk_the_history_uses() {
    let mut progress = eta_progress();
    progress["history"] =
        serde_json::json!({"runs":3, "series":2, "used_bytes":4096, "cap_bytes":1_073_741_824_u64});
    let job = job_with("Running", &progress);
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["progress"], progress);
}

#[test]
fn status_says_in_words_that_the_host_capped_the_jobs_memory() {
    let job = job_with(
        "Running",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown - declared 22 GiB, capped to 8 GiB\n"
    );
}

#[test]
fn overload_freeze_failure_explanation_notes_a_recent_unfreeze() {
    let mut job = job_with("Ended", &serde_json::json!(null));
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_ms":1, "ended_ms":61000, "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null, "steps":[], "diagnostics":[],
            "overload_freeze":{"since_ms":null,"total_ms":400,"last_unfreeze_ms":1000}
        }))
        .unwrap(),
    );
    let outcome = wrq_runner::Outcome::Failed(1);
    job.ended_ms = Some(61_000);
    assert_eq!(
        crate::client::job_explanation(&job, &outcome),
        "failed (exit 1); within a minute of an overload unfreeze"
    );
    job.ended_ms = Some(61_001);
    assert_eq!(
        crate::client::job_explanation(&job, &outcome),
        "failed (exit 1)"
    );
}

#[test]
fn a_job_killed_for_memory_names_the_cap_that_lowered_its_limit() {
    let capped = job_with(
        "Ended",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    assert_eq!(
        crate::client::job_explanation(&capped, &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; capped from 22 GiB by the host's container cap of 8 GiB"
    );
    let plain = job_with("Ended", &serde_json::json!(null));
    assert_eq!(
        crate::client::job_explanation(&plain, &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; resubmit with a higher limit"
    );
}

#[test]
fn a_job_whose_containers_passed_the_quota_together_says_so_and_names_the_largest() {
    let mut job = job_with("Ended", &serde_json::json!(null));
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_ms":1, "ended_ms":2, "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null, "steps":[], "diagnostics":[],
            "oom_reason":"the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
        }))
        .unwrap(),
    );
    assert_eq!(
        crate::client::job_explanation(&job, &wrq_runner::Outcome::Oom),
        "oom: the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
    );
}

#[test]
fn a_quota_reason_keeps_the_note_of_the_host_cap_that_lowered_the_quota() {
    let mut job = job_with(
        "Ended",
        &serde_json::json!({"memory_cap":{"declared_mib":22528, "cap_mib":8192}}),
    );
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"h", "started_ms":1, "ended_ms":2, "memory_limit":1024,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null, "steps":[], "diagnostics":[],
            "oom_reason":"the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)"
        }))
        .unwrap(),
    );
    assert_eq!(
        crate::client::job_explanation(&job, &wrq_runner::Outcome::Oom),
        "oom: the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB); \
         capped from 22 GiB by the host's container cap of 8 GiB"
    );
}

#[test]
fn kernel_oom_readings_keep_container_and_checkpoint_resume_advice() {
    let reason =
        "kernel OOM; last sampled container memory: `db` (anon 1 MiB, file 2 MiB, current 3 MiB)";
    let attempt = serde_json::from_value(serde_json::json!({
        "host":"h", "started_ms":1, "ended_ms":2, "memory_limit":1024,
        "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_ms":null, "steps":[], "diagnostics":[], "oom_reason":reason
    }))
    .unwrap();
    let mut container = job_with("Ended", &serde_json::json!(null));
    container.attempt = Some(attempt);
    let mut tla = checkpointed("tlc");
    tla.attempt = container.attempt.clone();
    let text = crate::client::job_explanation(&container, &wrq_runner::Outcome::Oom);
    assert!(text.contains("resubmit with a higher limit"), "{text}");
    assert!(text.contains(reason), "{text}");
    let text = crate::client::job_explanation(&tla, &wrq_runner::Outcome::Oom);
    assert!(
        text.contains("resume with wrq tla resume abc --memory <higher>"),
        "{text}"
    );
    assert!(text.contains(reason), "{text}");
}

#[test]
fn recovering_is_said_in_words_and_counts_the_jobs() {
    assert_eq!(
        recovering_note(0, None),
        "wrq: recovering: checking 0 running jobs against Docker; the list is the ledger's and may change"
    );
    assert!(recovering_note(1, None).contains("checking 1 running job against"));
    assert!(recovering_note(3, Some(2))
        .contains("checking 3 running jobs against Docker (2 of 3 checked)"));
}

#[test]
fn a_held_queue_is_said_with_its_time_its_age_and_its_reason() {
    let hold = |reason: &str| wrq_core::QueueHold {
        since_ms: (14 * 3600 + 2 * 60 + 11) * 1000,
        reason: reason.into(),
    };
    let at = |seconds_later: u64| (14 * 3600 + 2 * 60 + 11 + seconds_later) * 1000;
    assert_eq!(
        queue_hold_note(&hold("deploying 3f2a9c1"), at(190)),
        "queue held since 14:02:11 UTC (3m ago): deploying 3f2a9c1"
    );
    assert_eq!(
        queue_hold_note(&hold(""), at(7 * 3600 + 120)),
        "queue held since 14:02:11 UTC (7h 2m ago)"
    );
    assert_eq!(
        queue_hold_note(&hold(""), at(9)),
        "queue held since 14:02:11 UTC (9s ago)"
    );
}

/// A paused or OOM model check at size small with a checkpoint written by 4 workers, as a reply
/// carries it: without its job file, and with the workers a TLC checkpoint fixes when `engine` is TLC.
fn checkpointed(engine: &str) -> wrq_coordinator::Job {
    serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"model", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Paused", "outcome":null, "size":"Small",
        "submitted_ms":0, "cpu_ids":[], "attempt":null, "fault":null, "lease_until":0,
        "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlc x"},
        "checkpoint":{"attempt":"abc", "recovery":{"cpus":4,"fingerprint":55}},
        "checkpoint_workers":(engine == "tlc").then_some(4)
    }))
    .unwrap()
}

#[test]
fn a_tlc_checkpoint_is_resumed_with_more_time_or_memory_and_keeps_its_workers() {
    // TLC recovers only with the threads that wrote its checkpoint, so a bigger size is no help.
    let paused = wrq_runner::Outcome::Paused("at its 300s cap".into());
    let report = crate::client::job_explanation(&checkpointed("tlc"), &paused);
    assert!(report
        .lines()
        .next()
        .unwrap()
        .ends_with("It continues with 4 workers, the count its TLC checkpoint fixes."));
    assert_eq!(
        report.lines().nth(2).unwrap().trim(),
        "wrq tla resume abc --timeout 10m"
    );
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlc"), &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; resume with wrq tla resume abc --memory <higher>; \
         it continues with 4 workers, the count its TLC checkpoint fixes"
    );
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlx"), &paused)
            .lines()
            .nth(2)
            .unwrap()
            .trim(),
        "wrq tla resume abc --size medium"
    );
}

#[test]
fn a_pause_at_the_disk_cap_names_the_cap_and_a_resume_that_moves_it() {
    let paused = wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
        wrq_runner::PauseKind::Cap,
        "at its disk cap of 20.0 GiB (20.4 GiB reached); checkpoint snapshot-3",
    ));
    // The next size has a bigger cap.
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlx"), &paused)
            .lines()
            .nth(2)
            .unwrap()
            .trim(),
        "wrq tla resume abc --size medium"
    );
    let mut medium = checkpointed("tlx");
    medium.size = Some(wrq_core::Size::Medium);
    let report = crate::client::job_explanation(&medium, &paused);
    assert_eq!(
        report.lines().nth(2).unwrap().trim(),
        "wrq tla resume abc --size big"
    );
    // A longer timeout does not: only the host config can.
    let report = crate::client::job_explanation(&checkpointed("tlc"), &paused);
    assert!(report.contains("A host operator must raise the disk cap before resuming."));
    assert_eq!(report.lines().nth(2).unwrap().trim(), "wrq tla resume abc");
}

fn running(id: &str, running_s: u64, cap_s: u64) -> wrq_coordinator::DrainJob {
    wrq_coordinator::DrainJob {
        id: id.into(),
        name: "gate".into(),
        host: "pve".into(),
        running_s,
        cap_s,
        left_s: cap_s.saturating_sub(running_s),
    }
}

#[test]
fn queue_status_prints_the_complete_head_reason_from_http() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let reason = format!(
        "#1 test on pve: needs 8; tests pool: actual room 4.3 of 16 {}; lent pool: target 10.2 CPUs - busy 6.9 CPUs - ramp 0.0 CPUs - staged borrowers 0.0 CPUs",
        "long ramp detail ".repeat(30).trim_end(),
    );
    let body = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        head_waiting: Some(reason.clone()),
        head_memory_split: Some(wrq_core::MemorySplit {
            memory_mib: 8192,
            tmpfs_mib: 2624,
        }),
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/queue-status");
        request
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    let mut out = Vec::new();
    crate::client::execute(
        &crate::cli::Command::Queue {
            command: crate::cli::QueueCommand::Status,
        },
        &mut out,
    )
    .unwrap();
    assert!(String::from_utf8(out).unwrap().ends_with(&format!(
        "{reason}\nqueue head memory: 10816 MiB (8192 MiB + 2624 MiB tmpfs)\n"
    )));
    thread.join().unwrap();
}

#[test]
fn queue_status_says_when_the_hosts_are_idle_and_what_they_wait_for() {
    let hold = wrq_core::QueueHold {
        since_ms: 0,
        reason: "deploying".into(),
    };
    let view = wrq_coordinator::DrainView {
        jobs: vec![running("job-1", 300, 2700), running("job-2", 3300, 3600)],
        idle_in_s: 2400,
    };
    assert_eq!(
        queue_status_text(Some(&hold), &view, 190_000),
        "queue held since 00:00:00 UTC (3m ago): deploying\n\
         2 running; the hosts are idle within 40m00s\n\
         job-1 gate on pve: ran 5m00s of 45m00s, 40m00s left\n\
         job-2 gate on pve: ran 55m00s of 1h00m, 5m00s left\n"
    );
    let untimed = wrq_coordinator::DrainView {
        jobs: vec![running("build", 300, 0)],
        idle_in_s: 0,
    };
    assert_eq!(queue_status_text(None, &untimed, 0), "queue not held\n1 running; no finite idle bound\nbuild gate on pve: ran 5m00s, no time cap\n");
    // Past its cap a job is about to be stopped; a free queue says so, and nothing running is safe.
    let late = wrq_coordinator::DrainView {
        jobs: vec![running("job-3", 90, 60)],
        idle_in_s: 0,
    };
    assert_eq!(
        queue_status_text(None, &late, 0),
        "queue not held\n1 running; the hosts are idle within 0s\njob-3 gate on pve: ran 1m30s of 1m00s, 0s left\n"
    );
    assert_eq!(
        queue_status_text(None, &wrq_coordinator::DrainView::default(), 0),
        "queue not held\nnothing is running: a restart loses no job\n"
    );
}

#[test]
fn elastic_targets_text_formats_dry_run_and_cap_reached_lines() {
    let text = crate::client::elastic_targets_text(&[
        wrq_api::types::ElasticGroupTarget {
            group: "gcp-small".into(),
            serving_hosts: 1,
            draining_hosts: 0,
            desired_hosts: 3,
            min_hosts: 0,
            max_hosts: 4,
            unmet_jobs: 5,
            host_hours_used_today: 2.5,
            max_host_hours_per_day: 24,
            spending_cap_reached: false,
            dry_run: true,
            reason: "unmet_demand".into(),
        },
        wrq_api::types::ElasticGroupTarget {
            group: "gcp-cap".into(),
            serving_hosts: 0,
            draining_hosts: 1,
            desired_hosts: 0,
            min_hosts: 0,
            max_hosts: 2,
            unmet_jobs: 1,
            host_hours_used_today: 10.0,
            max_host_hours_per_day: 10,
            spending_cap_reached: true,
            dry_run: false,
            reason: "spending_cap".into(),
        },
    ]);
    assert!(text.contains(
        "elastic gcp-small (dry-run): desired 3 (serving 1, draining 0, bounds 0..=4, unmet 5, 2.5/24h, unmet_demand)\n"
    ));
    assert!(text.contains(
        "elastic gcp-cap (live): desired 0 (serving 0, draining 1, bounds 0..=2, unmet 1, 10.0/10h, cap reached, spending_cap)\n"
    ));
}

fn line(service: &str, stream: Stream, text: &str, newline: bool) -> LogLine {
    LogLine {
        sequence: 0,
        newline,
        timestamp_ms: 0,
        service: service.into(),
        stream,
        text: text.into(),
    }
}

fn sidecar_logs() -> Vec<LogLine> {
    vec![
        line("job", Stream::Stdout, "test a ... ok", true),
        line("db", Stream::Stderr, "LOG:  checkpoint starting", true),
        line("job", Stream::Stderr, "running 1 test", true),
        line("wrq", Stream::Marker, "wrq: note", true),
        line("db", Stream::Stdout, "ready", true),
        line("job", Stream::Stderr, "no newline", false),
    ]
}

fn replayed(main: Option<&str>) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    replay(sidecar_logs(), main, &mut out, &mut err).unwrap();
    (
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn replay_keeps_the_main_services_lines_on_their_own_streams_and_drops_the_sidecars() {
    let (out, err) = replayed(Some("job"));
    assert_eq!(out, "test a ... ok\n");
    assert_eq!(err, "running 1 test\nwrq: note\nno newline\n");
}

#[test]
fn replay_with_sidecars_prints_every_line_on_its_stream() {
    let (out, err) = replayed(None);
    assert_eq!(out, "test a ... ok\nready\n");
    assert_eq!(
        err,
        "LOG:  checkpoint starting\nrunning 1 test\nwrq: note\nno newline\n"
    );
}

/// A job in the paused phase whose outcome is a pause of `kind`.
fn paused_as(kind: &str) -> wrq_coordinator::Job {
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
    let mut reply = serde_json::to_value(wrq_coordinator::Response {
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

#[test]
fn ls_summary_keeps_display_and_json_fields() {
    let mut running = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    running["attempt"] = serde_json::json!({
        "host": "host", "started_ms": 1, "ended_ms": null, "memory_limit": 100,
        "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 1, "peak_memory": 1, "container_count": 1},
        "last_output_ms": 42, "steps": [], "diagnostics": []
    });
    let running: wrq_coordinator::Job = serde_json::from_value(running).unwrap();
    for job in [running, paused_as("cap")] {
        let summary: wrq_api::types::ClientJobSummary =
            serde_json::from_value(serde_json::to_value(&job).unwrap()).unwrap();
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["id"], job.id);
        assert_eq!(json["source"]["worktree"], job.source.worktree);
        assert_eq!(json["phase"], format!("{:?}", job.phase));
        if json["phase"] == "Running" {
            assert_eq!(json["attempt"]["last_output_ms"], 42);
            assert!(json["attempt"].get("level_series").is_none());
        }
        assert!(json.get("prior_level_series").is_none());
        assert!(json.get("tree").is_none());
        let mut envelope = serde_json::json!({"jobs": [json]});
        crate::http_reads::expand_listing(&mut envelope);
        let decoded: wrq_coordinator::Job =
            serde_json::from_value(envelope["jobs"][0].clone()).unwrap();
        let mut before = Vec::new();
        let mut after = Vec::new();
        write_jobs(&[job], false, &mut before).unwrap();
        write_jobs(&[decoded], false, &mut after).unwrap();
        assert_eq!(before, after);
    }
}

#[test]
fn status_names_each_pause_by_its_kind_in_the_phase_column() {
    let words: Vec<_> = ["requested", "cap", "interrupted", "resume_failed"]
        .into_iter()
        .map(|kind| {
            let mut out = Vec::new();
            write_jobs(&[paused_as(kind)], false, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        })
        .collect();
    assert_eq!(
        words,
        [
            "abc model Paused test /a Paused(\"at its 300s cap\")\n",
            "abc model AtCap test /a Paused(\"at its 300s cap\")\n",
            "abc model Interrupted test /a Paused(\"at its 300s cap\")\n",
            "abc model ResumeFailed test /a Paused(\"at its 300s cap\")\n",
        ]
    );
}

#[test]
fn only_a_job_with_sidecars_has_a_main_service_to_filter_by() {
    let mut job = job_with("Running", &serde_json::json!(null));
    job.name = "gate".into();
    job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
    assert_eq!(main_service(&job), None);
    job.job_file
        .push_str("[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n");
    assert_eq!(main_service(&job).as_deref(), Some("job"));
}

#[test]
fn status_says_pausing_for_a_job_with_a_pause_requested() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["pause_requested"] = serde_json::json!(true);
    let job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[job], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running pausing test /a written unknown\n"
    );
}

#[test]
fn ls_paused_includes_cap_stops_in_text_but_not_in_json() {
    let jobs: Vec<_> = ["requested", "cap", "interrupted", "resume_failed"]
        .map(paused_as)
        .into();
    let running = job_with("Running", &serde_json::json!(null));
    // A TLA job the memory limit stopped with a kept checkpoint: in the paused phase, with an
    // outcome that is no pause. The page lists it under Paused, so `--paused` must.
    let mut oom = serde_json::to_value(job_with("Paused", &serde_json::json!(null))).unwrap();
    oom["id"] = serde_json::json!("oom");
    oom["outcome"] = serde_json::json!("Oom");
    let oom: wrq_coordinator::Job = serde_json::from_value(oom).unwrap();
    let all: Vec<_> = jobs.iter().chain([&running, &oom]).cloned().collect();
    let kept = |paused, at_cap, json| {
        let args = crate::cli::LsArgs {
            scope: crate::cli::Scope { all: true, json },
            paused,
            at_cap,
            limit: None,
            before: None,
            all_pages: false,
        };
        all.iter()
            .filter(|job| crate::client::listed(job, &args))
            .map(|job| {
                job.pause_kind()
                    .map_or_else(|| job.id.clone(), |kind| kind.name().to_owned())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kept(false, false, false).len(),
        6,
        "no flag lists every job"
    );
    assert_eq!(
        kept(true, false, false),
        ["requested", "cap", "interrupted", "resume_failed", "oom"]
    );
    assert_eq!(
        kept(true, false, true),
        ["requested", "interrupted", "resume_failed", "oom"]
    );
    assert_eq!(kept(false, true, false), ["cap"]);
    assert_eq!(kept(true, true, true).len(), 5);
    assert_eq!(running.pause_kind(), None);
}

#[test]
fn ls_next_command_preserves_filters_and_quotes_cursor() {
    let (command, _) = crate::cli::parse([
        "wrq", "ls", "--all", "--json", "--paused", "--at-cap", "--limit", "7",
    ])
    .unwrap();
    let crate::cli::Command::Ls(args) = command else {
        panic!("expected ls")
    };
    assert_eq!(
        crate::client::next_ls_command(&args.scope, &args, "a'b"),
        "wrq ls --all --json --paused --at-cap --limit 7 --before='a'\\''b'"
    );
    let (command, _) = crate::cli::parse(["wrq", "ls"]).unwrap();
    let crate::cli::Command::Ls(args) = command else {
        panic!("expected ls")
    };
    assert_eq!(
        crate::client::next_ls_command(&args.scope, &args, "id"),
        "wrq ls --before id"
    );
}

#[test]
fn ls_parses_the_paused_and_at_cap_filters() {
    let (parsed, context) =
        crate::cli::parse(["wrq", "ls", "--paused", "--at-cap", "--all"]).unwrap();
    assert_eq!(context, None);
    assert_eq!(
        parsed,
        crate::cli::Command::Ls(crate::cli::LsArgs {
            scope: crate::cli::Scope {
                all: true,
                json: false
            },
            paused: true,
            at_cap: true,
            limit: None,
            before: None,
            all_pages: false,
        })
    );
    crate::cli::parse(["wrq", "status", "--paused"]).unwrap_err();
}

#[test]
fn status_and_ls_show_only_the_server_rounding_clause() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] = serde_json::json!({"cpus":4, "pool_size":null, "memory_mib":2048, "cap_secs":null, "cpu_rounded_from":3, "cpu_rounding":"asked 3 CPUs, got 4: whole cores"});
    let job: wrq_coordinator::Job = serde_json::from_value(value.clone()).unwrap();
    for full in [false, true] {
        let mut out = Vec::new();
        crate::client::write_jobs_detail(std::slice::from_ref(&job), false, full, &mut out)
            .unwrap();
        let cpu_note = if full {
            "  CPU: no reading: not sampled yet\n"
        } else {
            ""
        };
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("abc model Running test /a written unknown - asked 3 CPUs, got 4: whole cores\n{cpu_note}")
        );
    }
    value["admitted"]
        .as_object_mut()
        .unwrap()
        .remove("cpu_rounding");
    value["admitted"]
        .as_object_mut()
        .unwrap()
        .remove("cpu_rounded_from");
    let ordinary: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[ordinary], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n"
    );
}

#[test]
fn status_shows_the_pool_quota_even_with_a_legacy_pool_mode() {
    for (mode, cpus, label) in [
        ("limit", 8, "limit 8 CPUs"),
        ("limit", 1, "limit 1 CPU"),
        ("shares", 4, "limit 4 CPUs"),
    ] {
        let mut value =
            serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
        value["admitted"] = serde_json::json!({"cpus":cpus, "pool_size":16, "pool_mode":mode, "memory_mib":2048, "cap_secs":null});
        let job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
        let mut out = Vec::new();
        write_jobs(&[job], false, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("abc model Running test /a written unknown pool {label}\n")
        );
    }
}

#[test]
fn status_shows_lent_allocation_and_last_confirmed_move() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] = serde_json::json!({"cpus":4,"pool_size":12,"pool_mode":"limit","pool_lent":true,"memory_mib":2048,"cap_secs":null});
    for (state, label) in [
        ("pending", "pending"),
        ("lent", "confirmed on lent TLA CPUs"),
        ("tests", "confirmed on tests pool CPUs"),
        ("unknown", "unknown"),
    ] {
        value["lent_placement"] = serde_json::json!(state);
        let job: wrq_coordinator::Job = serde_json::from_value(value.clone()).unwrap();
        let mut out = Vec::new();
        write_jobs_detail(&[job], false, true, &mut out).unwrap();
        assert!(String::from_utf8(out).unwrap().contains(&format!(
            " lent pool limit 4 CPUs reserved · CPU placement: {label}\n"
        )));
    }

    value["admitted"]["pool_lent"] = serde_json::json!(false);
    value["lent_move"] = serde_json::json!({"at_ms":12345,"cpu_ids":[16,17]});
    let job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs_detail(&[job], false, true, &mut out).unwrap();
    assert!(String::from_utf8(out)
        .unwrap()
        .contains(" pool limit 4 CPUs · lent pool moved at 12345 Unix ms to CPUs 16, 17"));
}

#[test]
fn status_shows_the_pool_quota_without_pool_mode() {
    let mut value = serde_json::to_value(job_with("Running", &serde_json::json!(null))).unwrap();
    value["admitted"] =
        serde_json::json!({"cpus":4, "pool_size":16, "memory_mib":2048, "cap_secs":null});
    let job: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(std::slice::from_ref(&job), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown pool limit 4 CPUs\n"
    );
    // A job pinned to ids says nothing of a pool; the JSON carries the admission.
    let mut value = serde_json::to_value(&job).unwrap();
    value["admitted"]["pool_size"] = serde_json::json!(null);
    let pinned: wrq_coordinator::Job = serde_json::from_value(value).unwrap();
    let mut out = Vec::new();
    write_jobs(&[pinned], false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "abc model Running test /a written unknown\n"
    );
    let mut out = Vec::new();
    write_jobs(&[job], true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json[0]["admitted"]["pool_size"], 16);
}

#[test]
fn parse_hex_sha256_validates_length_and_hex() {
    let ok = crate::client::parse_hex_sha256(
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    assert_eq!(ok[0], 0x01);
    assert_eq!(ok[7], 0xef);
    crate::client::parse_hex_sha256("abcd").unwrap_err();
    crate::client::parse_hex_sha256(
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
    )
    .unwrap_err();
}

#[test]
fn resolve_quic_auth_token_reads_podman_secret_file() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let secret = dir.path().join("wrq-runner-token");
    std::fs::write(&secret, "  podman-secret-value\n").unwrap();
    assert_eq!(
        crate::client::resolve_quic_auth_token(Some(&secret), None, None, "--manager").unwrap(),
        "podman-secret-value"
    );
    let empty = dir.path().join("empty");
    std::fs::write(&empty, "  \n").unwrap();
    crate::client::resolve_quic_auth_token(Some(&empty), None, None, "--manager").unwrap_err();
    crate::client::resolve_quic_auth_token(
        Some(&dir.path().join("missing")),
        None,
        None,
        "--manager",
    )
    .unwrap_err();
    crate::client::resolve_quic_auth_token(None, Some("secret/wrq/runner"), None, "--manager")
        .unwrap_err();
    assert_eq!(
        crate::client::resolve_quic_auth_token(None, None, Some("inline-tok"), "--manager")
            .unwrap(),
        "inline-tok"
    );
    crate::client::resolve_quic_auth_token(None, None, None, "--manager").unwrap_err();
}

#[test]
fn resolve_host_and_socket_addr_support_flags_and_env() {
    assert_eq!(
        crate::client::resolve_host(Some("node2"), false).unwrap(),
        "node2"
    );
    assert_eq!(crate::client::resolve_host(None, true).unwrap(), "local");
    crate::client::resolve_host(None, false).unwrap_err();
    crate::client::resolve_host(Some("  "), false).unwrap_err();

    let addr: std::net::SocketAddr = "127.0.0.1:4433".parse().unwrap();
    assert_eq!(
        crate::client::resolve_socket_addr(Some(addr), "WRQ_TEST_UNUSED_ADDR").unwrap(),
        Some(addr)
    );
    assert_eq!(
        crate::client::resolve_socket_addr(None, "WRQ_TEST_UNUSED_ADDR").unwrap(),
        None
    );
    assert_eq!(
        crate::client::resolve_socket_addr_from(None, Some(" 127.0.0.1:4433 "), "WRQ_MANAGER_ADDR")
            .unwrap(),
        Some(addr)
    );
    crate::client::resolve_socket_addr_from(None, Some("not-an-addr"), "WRQ_MANAGER_ADDR")
        .unwrap_err();
    assert!(crate::client::default_runner_platform().starts_with("linux/"));
}

#[test]
fn explain_outcome_describes_tla_parse_error_exit_65() {
    let mut job: wrq_coordinator::Job = serde_json::from_value(serde_json::json!({
        "id": "j-parse-65",
        "source": {
            "project": "wrq",
            "worktree": "/tmp/wt",
            "agent": null,
            "branch": null,
            "repository": null,
            "owner": null
        },
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": "Ended",
        "outcome": { "Failed": 65 },
        "submitted_ms": 1000,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0,
        "tla": {
            "configuration": "Spec.cfg",
            "size": null,
            "identity": "tlc 1.8"
        }
    }))
    .unwrap();
    let msg = crate::client::explain_outcome(&job, &wrq_runner::Outcome::Failed(65), None);
    assert_eq!(msg, "parse or semantic error (exit 65)");
    job.tla = None;
    let non_tla = crate::client::explain_outcome(&job, &wrq_runner::Outcome::Failed(65), None);
    assert_eq!(non_tla, "failed (exit 65)");
}

#[test]
fn build_tla_summary_extracts_all_fields_and_outcome_labels() {
    let log = "\
Auto-symmetry detected: 1 symmetry set
Progress(2) at now: 40 states generated, 20 distinct states found, 0 states left on queue.
Error: Invariant Safety is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Step line 5, col 1 of module M>
/\\ x = 1
";
    let mut job: wrq_coordinator::Job = serde_json::from_value(serde_json::json!({
        "id": "j-sum",
        "source": {
            "project": "wrq",
            "worktree": "/tmp/wt",
            "agent": null,
            "branch": null,
            "repository": null,
            "owner": null
        },
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": "Ended",
        "outcome": "Unexpected",
        "submitted_ms": 1000,
        "prior_running_ms": 500,
        "cpu_ids": [],
        "attempt": {
            "host": "pve",
            "started_ms": 1000,
            "ended_ms": 2200,
            "memory_limit": 1024,
            "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
            "steps": [],
            "diagnostics": [],
            "facts": null
        },
        "fault": null,
        "host": null,
        "lease_until": 0,
        "tla": {
            "configuration": "Spec.cfg",
            "size": null,
            "identity": "tlc 1.8"
        }
    }))
    .unwrap();
    let summary = crate::client::build_tla_summary("j-sum", Some(&job), 1, log);
    assert_eq!(summary.engine.as_deref(), Some("tlc"));
    assert_eq!(summary.outcome, "unexpected");
    assert_eq!(summary.exit_code, 1);
    assert_eq!(summary.violation_type.as_deref(), Some("invariant"));
    assert_eq!(summary.violation_name.as_deref(), Some("Safety"));
    assert_eq!(summary.running_ms, 1700);
    assert_eq!(summary.trace_length, 2);
    assert_eq!(summary.actions, vec!["Step"]);
    assert!(summary.counts.unwrap().optimization_reduced);

    for (outcome, expected) in [
        (wrq_runner::Outcome::Passed, "passed"),
        (wrq_runner::Outcome::Failed(65), "failed"),
        (wrq_runner::Outcome::Oom, "oom"),
        (wrq_runner::Outcome::Timeout, "timeout"),
        (wrq_runner::Outcome::Cancelled, "cancelled"),
        (
            wrq_runner::Outcome::Paused(wrq_runner::Pause::new(wrq_runner::PauseKind::Cap, "cap")),
            "paused",
        ),
        (wrq_runner::Outcome::Error("boom".into()), "error"),
    ] {
        job.outcome = Some(outcome);
        let s = crate::client::build_tla_summary("j-sum", Some(&job), 0, "");
        assert_eq!(s.outcome, expected);
    }
    for (code, expected) in [
        (0, "passed"),
        (70, "error"),
        (75, "paused"),
        (124, "timeout"),
        (130, "cancelled"),
        (137, "oom"),
        (65, "failed"),
    ] {
        let fallback = crate::client::build_tla_summary("j-none", None, code, "");
        assert_eq!(fallback.outcome, expected);
    }
}

fn make_container_worktree() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(
        dir.path().join("compose.yml"),
        "services: {job: {image: alpine}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".wrq.toml"),
        "[jobs.gate]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n",
    )
    .unwrap();
    dir
}

#[test]
fn source_digest_command_prints_json_and_text() {
    use crate::client::source_digest;

    let dir = make_container_worktree();
    let mut json_out = Vec::new();
    let code = source_digest(
        &crate::cli::SourceDigestArgs {
            dir: Some(dir.path().to_path_buf()),
            json: true,
        },
        &mut json_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    let tree_sha = parsed["source_tree_sha256"].as_str().unwrap().to_owned();
    let archive_sha = parsed["archive_sha256"].as_str().unwrap().to_owned();
    assert!(tree_sha.starts_with("sha256:"));
    assert!(archive_sha.starts_with("sha256:"));
    assert_eq!(parsed["file_count"].as_u64(), Some(2));

    let mut text_out = Vec::new();
    let code = source_digest(
        &crate::cli::SourceDigestArgs {
            dir: Some(dir.path().to_path_buf()),
            json: false,
        },
        &mut text_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let text = String::from_utf8(text_out).unwrap();
    assert!(text.contains(&tree_sha), "{text}");
    assert!(text.contains(&archive_sha), "{text}");
}

#[test]
fn submit_receipt_verification_and_coordinator_enforcement() {
    use crate::client::verify_submit_receipt;
    use std::fs;
    use wrq_coordinator::{Coordinator, Request, SqliteStore, Submission};

    let dir = make_container_worktree();
    let pkg = crate::source::package(dir.path(), 1024 * 1024).unwrap();
    let tree_sha = pkg.source_tree_sha256;
    let archive_sha = pkg.archive_sha256;
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        1_000,
    )
    .unwrap();
    let mut sub = Submission {
        id: "receipt-job".into(),
        source: crate::source::identify(dir.path()).unwrap().1,
        job_file: fs::read_to_string(dir.path().join(".wrq.toml")).unwrap(),
        name: "gate".into(),
        args: vec![],
        archive: pkg.archive.clone(),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: None,
        expect_source_sha256: Some(tree_sha.clone()),
    };
    let mut req = Request::new("submit");
    req.submission = Some(sub.clone());
    let resp = coordinator.handle(&req, 1_000).unwrap();
    let job = &resp.jobs[0];
    assert_eq!(job.archive_sha256.as_deref(), Some(archive_sha.as_str()));
    assert_eq!(job.source_tree_sha256.as_deref(), Some(tree_sha.as_str()));

    verify_submit_receipt(
        Some(job),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap();
    let bad_sha = format!("sha256:{}", "0".repeat(64));
    let _ = verify_submit_receipt(Some(job), Some(&(bad_sha.clone(), tree_sha.clone())), true)
        .unwrap_err();
    let _ = verify_submit_receipt(
        Some(job),
        Some(&(archive_sha.clone(), bad_sha.clone())),
        true,
    )
    .unwrap_err();
    let _ = verify_submit_receipt(None, Some(&(archive_sha.clone(), tree_sha.clone())), true)
        .unwrap_err();
    verify_submit_receipt(None, Some(&(archive_sha.clone(), tree_sha.clone())), false).unwrap();
    let mut unacked = job.clone();
    unacked.archive_sha256 = None;
    let _ = verify_submit_receipt(
        Some(&unacked),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap_err();
    let mut unacked_tree = job.clone();
    unacked_tree.source_tree_sha256 = None;
    let _ = verify_submit_receipt(
        Some(&unacked_tree),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap_err();
    verify_submit_receipt(Some(job), None, false).unwrap();

    assert_eq!(
        crate::client::check_expected_source_sha256(None, &tree_sha).unwrap(),
        None
    );
    assert_eq!(
        crate::client::check_expected_source_sha256(Some(&tree_sha), &tree_sha).unwrap(),
        Some(tree_sha.clone())
    );
    let _ = crate::client::check_expected_source_sha256(Some(&bad_sha), &archive_sha).unwrap_err();
    let _ = crate::client::check_expected_source_sha256(Some("bad"), &archive_sha).unwrap_err();
    let json_rec = crate::client::submit_json_record(
        None,
        "receipt-job".into(),
        Some((archive_sha.clone(), tree_sha.clone())),
    );
    assert_eq!(json_rec["archive_sha256"], archive_sha);
    assert_eq!(json_rec["source_tree_sha256"], tree_sha);
    assert!(
        crate::client::submit_json_record(Some("Spec.cfg".into()), "m".into(), None)
            .get("archive_sha256")
            .is_none()
    );

    sub.id = "receipt-mismatch".into();
    sub.expect_source_sha256 = Some(bad_sha);
    req.submission = Some(sub);
    let err = coordinator.handle(&req, 2_000).unwrap_err().to_string();
    assert!(err.contains("source tree digest mismatch"), "{err}");
}
