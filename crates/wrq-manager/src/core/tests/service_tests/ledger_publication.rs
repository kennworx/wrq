#[test]
fn private_replay_stays_passive_until_ledger_promotion_and_closes_on_shutdown() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let _docker = wrq_runner::MockEngine::install();
    for enabled in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let working = root.join("working.sqlite");
        let legacy = TcpListener::bind("127.0.0.1:0").unwrap();
        let replay = enabled.then(|| TcpListener::bind("127.0.0.1:0").unwrap());
        let mut clients: Vec<_> = std::iter::once(&legacy).chain(replay.as_ref()).map(|listener| {
            let mut socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(80))).unwrap();
            write!(socket, "GET /api/v1/client/replay?id=missing&seq=0&offset=0 HTTP/1.1\r\nHost: fixture\r\n\r\n").unwrap();
            socket
        }).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::clone(&stop);
        let config = crate::store_tests::state().ledger.config().clone();
        let (finished, result) = std::sync::mpsc::channel();
        let task = std::thread::spawn({
            let root = root.clone();
            let working = working.clone();
            move || {
                let result = crate::service::serve_inner_with_poll(
                    &root,
                    config,
                    wrq_runner::RunnerConfig::default(),
                    120_000,
                    ArchiveLimits::default(),
                    Duration::from_secs(180),
                    &shutdown,
                    None,
                    crate::service::HttpStartup::Passive(legacy, replay, working),
                    20,
                    None,
                    None,
                    None,
                );
                finished.send(result.map(|_| ())).unwrap();
            }
        });
        let guard = Instant::now() + Duration::from_secs(2);
        while crate::Startup::read(&root)
            .is_none_or(|report| report.step != "ledger ready for publication")
        {
            assert!(
                Instant::now() < guard,
                "service did not reach the publication fence"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(2));
        }
        for socket in &mut clients {
            assert!(matches!(
                socket.read(&mut [0; 1]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ));
        }
        fs::rename(&working, root.join("state.sqlite")).unwrap();
        fs::write(working.with_file_name("published"), "").unwrap();
        for socket in &mut clients {
            use std::io::BufRead;
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut head = String::new();
            std::io::BufReader::new(socket)
                .read_line(&mut head)
                .unwrap();
            assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
        }
        stop.store(true, Ordering::Relaxed);
        result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        task.join().unwrap();
        if let Some(private) = clients.get_mut(1) {
            let mut remaining = Vec::new();
            private.read_to_end(&mut remaining).unwrap();
        }
    }
}

#[test]
fn working_ledger_failed_publication_preserves_original_artifacts() {
    use crate::{Manager, SqliteStore, Store};
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (runner, _created) = ended_job(&root, false);
    let ledger = root.join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut original = Manager::open(
        SqliteStore::open(&ledger).unwrap(),
        root.clone(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let job = original.state.jobs.get_mut("job-1").unwrap();
    let tree = job.tree.clone();
    let archive = tree.with_extension("tar.gz");
    fs::write(&archive, "input").unwrap();
    let checkpoint = root.join("attempts/checkpoints/job-1-prior");
    fs::create_dir_all(&checkpoint).unwrap();
    fs::write(checkpoint.join("proof"), "checkpoint").unwrap();
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "job-1-prior".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    original.store.save(&original.state).unwrap();
    drop(original);
    let working = root.join("working.sqlite");
    fs::copy(&ledger, &working).unwrap();
    // Fail the readiness report after private reconciliation, without publishing the copy.
    fs::create_dir(root.join("startup.sqlite")).unwrap();
    let result = crate::service::serve_inner_with_poll(
        &root,
        config,
        runner,
        120_000,
        ArchiveLimits::default(),
        Duration::from_secs(180),
        &Arc::default(),
        None,
        crate::service::HttpStartup::Passive(
            std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
            None,
            working.clone(),
        ),
        20,
        None,
        None,
        None,
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("publication readiness"));
    let published = SqliteStore::open(&ledger).unwrap().load().unwrap().unwrap();
    let private = SqliteStore::open(&working)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(private.jobs["job-1"].phase, wrq_runner::Phase::Ended);
    let job = &published.jobs["job-1"];
    assert_eq!(job.phase, wrq_runner::Phase::Running);
    assert_eq!(job.checkpoint.as_ref().unwrap().attempt, "job-1-prior");
    assert!(tree.is_dir());
    assert_eq!(fs::read_to_string(archive).unwrap(), "input");
    assert_eq!(
        fs::read_to_string(checkpoint.join("proof")).unwrap(),
        "checkpoint"
    );
}

fn query_service(
    root: &std::path::Path,
    config: wrq_runner::RunnerConfig,
    request: &Request,
) -> crate::Response {
    let thread_root = root.to_owned();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner(
            &thread_root,
            crate::store_tests::state().ledger.config().clone(),
            config,
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(180),
            &thread_stop,
            None,
            None,
        )
    });
    wait_recovered(root);
    let mut output = Vec::new();
    crate::proxy(
        root,
        &request.verb,
        Cursor::new(format!("{}\n", serde_json::to_string(request).unwrap())),
        &mut output,
    )
    .unwrap();
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
    serde_json::from_slice(&output).unwrap()
}
