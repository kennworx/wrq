// r[verify ci.named-registration]
// r[verify ci.settings-pin]
#[test]
fn pool_forgejo_named_registration_starts_on_the_less_loaded_host() {
    pool_forgejo_named_registration(Card::Present);
}

// r[verify ci.registration-refusal]
#[test]
fn pool_forgejo_named_registration_refuses_a_missing_secret() {
    pool_forgejo_named_registration(Card::Absent);
}

// r[verify ci.registration-refusal]
#[test]
fn pool_forgejo_named_registration_refuses_a_fifo_without_a_writer() {
    pool_forgejo_named_registration(Card::Fifo);
}

// r[verify ci.settings-pin]
#[test]
fn pool_forgejo_named_registration_retains_the_pin_for_host_local_files() {
    for local_path in [
        "ca_file='/only-on-settings/ca.pem'",
        "docker_socket='/only-on-settings/engine.sock'",
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let pool = forgejo_pool_with_busier_settings_host(dir.path(), "runner:fake", local_path);
        let mut mgr = enqueue_named_forgejo(dir.path(), pool);
        assert_eq!(
            mgr.state
                .pool
                .as_mut()
                .unwrap()
                .admit_next(|_| true)
                .unwrap()
                .host,
            "0",
            "{local_path}"
        );
    }
}

#[derive(Clone, Copy)]
enum Card {
    Present,
    Absent,
    Fifo,
}

fn pool_forgejo_named_registration(card: Card) {
    use crate::runner_transport::RunnerRequest;
    use std::os::unix::fs::PermissionsExt;

    let present = matches!(card, Card::Present);
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let created = OnTheFake::new(&fake, &root, "1");
    // The inspecting runner translates the standard engine path to this fixture's own socket.
    let engine = format!(
        "{}:{}",
        wrq_core::ForgejoConfig::DEFAULT_DOCKER_SOCKET,
        created.socket()
    );
    assert_eq!(
        fake.docker(&["create", "--name", "named-runner", "-v", &engine, "alpine"])
            .code,
        0
    );
    std::env::set_var("WRQ_RUNNER_CONTAINER", "named-runner");
    let secrets = root.join("runner-secrets");
    fs::create_dir(&secrets).unwrap();
    std::env::set_var("WRQ_RUNNER_SECRETS_DIR", &secrets);
    // A deliberately unusable test value, not a Forgejo credential.
    let registration =
        r#"{"uuid":"test-runner","address":"https://forge.invalid/","token":"not-a-credential"}"#;
    let file = secrets.join("ci-card");
    match card {
        Card::Present => {
            fs::write(&file, registration).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        Card::Absent => (),
        Card::Fifo => assert!(Command::new("mkfifo")
            .arg("-m")
            .arg("600")
            .arg(file)
            .status()
            .unwrap()
            .success()),
    }
    let pool = forgejo_pool_with_busier_settings_host(&root, &created.image, "");
    let mut mgr = enqueue_named_forgejo(&root, pool);
    let placed = mgr
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(placed.host, "1");
    let id = placed.admission.id.to_string();
    let mut job = mgr.state.jobs[&id].clone();
    job.host = Some(placed.host);
    job.cpu_ids.clone_from(&placed.admission.cpus);
    let origin = crate::forge_adapter::Forgejo::job_config(&mgr.state, &job).unwrap();
    assert_eq!(origin.api_url, "https://forge.invalid/api/v1");
    let mut request = RunnerRequest::new("runner-start", &id);
    let compose = job.ci.as_ref().unwrap().compose();
    request.archive = Some(crate::archive_tests::archive_files(&[(
        crate::forgejo_job::COMPOSE_FILE,
        &compose,
    )]));
    request.job = Some(job);
    request.admission = Some(placed.admission);
    let payload = serde_json::to_value(&request).unwrap();
    assert_eq!(payload["job"]["ci"]["registration_secret"], "ci-card");
    assert_eq!(payload["job"]["ci"]["registration_file"], "");
    let wire = payload.to_string();
    assert!(!wire.contains("/mgr-only/"));
    assert!(!wire.contains("not-a-credential"));
    let runner_root = root.join("runner");
    let runner = Arc::new(
        wrq_runner::Runner::open(
            runner_root.join("attempts"),
            wrq_runner::RunnerConfig {
                host: "1".into(),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let reply = forgejo_start_wire(&runner_root, &runner, &wire);
    let containers = containers("1", &id);
    if present {
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert_eq!(reply.attempt.unwrap().host, "1");
        assert_eq!(read_in(&containers[0], "/data/.runner"), registration);
        release("1", &id);
        wait_for("one-job cleanup", || {
            runner.poll(&id).unwrap().phase == Phase::Ended
        });
        assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    } else {
        assert_eq!(
            reply.error.as_deref(),
            Some("cannot read Forgejo registration secret \"ci-card\"")
        );
        assert!(reply.safe_to_release);
        assert!(containers.is_empty());
    }
    assert_eq!(fake.docker(&["rm", "named-runner"]).code, 0);
}

fn enqueue_named_forgejo(root: &Path, pool: wrq_core::Pool) -> crate::Manager<crate::SqliteStore> {
    let mut mgr = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_owned(),
        pool,
        120_000,
    )
    .unwrap();
    assert!(mgr
        .place_ci_jobs(&crate::forgejo_ci_tests::waiting(&["named"]), 1, 60_000)
        .unwrap()
        .is_none());
    mgr
}

fn forgejo_pool_with_busier_settings_host(
    root: &Path,
    image: &str,
    extras: &str,
) -> wrq_core::Pool {
    use wrq_core::{HostConfig, JobId, JobKind, JobRequest};

    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let resources = "[cpus]\ngeneral=[0,1,2,3]\ntla=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n";
    let config = HostConfig::parse(&format!(
        "{resources}[forges.forgejo]\nkind='forgejo'\napi_url='https://forge.invalid/api/v1'\n\
         repositories=['owner/repo']\ntoken_file='/mgr-only/token'\nregistration_file='/mgr-only/card'\n\
         registration_secret='ci-card'\nimage={image:?}\nconfig_dir={:?}\ndefault_cpus=2\n{extras}\n",
        root.join("config"),
    ))
    .unwrap();
    let first = &mut pool.hosts.get_mut("0").unwrap().ledger;
    first.reload(config);
    first
        .submit(JobRequest {
            id: JobId::new("holder"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    first.admit_matching(|_| true).unwrap();
    pool.hosts
        .get_mut("1")
        .unwrap()
        .ledger
        .reload(HostConfig::parse(resources).unwrap());
    pool
}

fn forgejo_start_wire(
    root: &Path,
    runner: &Arc<wrq_runner::Runner>,
    wire: &str,
) -> crate::runner_transport::RunnerReply {
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let root = root.to_owned();
    let runner = Arc::clone(runner);
    // Read with a deadline before joining so a stuck open cannot hang the regression test.
    let task = std::thread::spawn(move || {
        crate::runner_service::respond(
            &root,
            &runner,
            &crate::runner_service::AttemptLocks::default(),
            &std::sync::RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
    });
    writeln!(client, "runner-start\n{wire}").unwrap();
    let reply = serde_json::from_reader(client).expect("runner replied before the read deadline");
    task.join().unwrap();
    reply
}
