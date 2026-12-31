//! Manual measurements of page reads against the real coordinator loop.
use crate::{Manager, SqliteStore, Store};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Barrier,
    },
    time::{Duration, Instant},
};

fn seed_ledger(root: &Path, config: &wrq_core::HostConfig, ended: usize) -> Vec<crate::Job> {
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    for number in 0..20 {
        let id = format!("job-{number}");
        let mut submission = crate::manager_tests::submission();
        submission.id = id.clone();
        submission.lease = None;
        submission.job_file = submission
            .job_file
            .replace("timeout='5s'", "timeout='600s'");
        submission
            .job_file
            .push_str("\ncommand=['sh','-c','echo started; sleep 600']\n");
        crate::fixtures::submit(&mut coordinator, submission, 1000).unwrap();
        std::fs::write(
            coordinator.state.jobs[&id].tree.join("compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n",
        )
        .unwrap();
    }
    // The existing fixture constructs attempts, level series and resource samples.
    crate::runner_use_tests::ended_jobs(&mut coordinator, ended, (12, 12));
    let jobs = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.id.starts_with("job-"))
        .cloned()
        .collect();
    coordinator.store.save(&coordinator.state).unwrap();
    jobs
}

fn read(address: &str, path: &str) -> (f64, String, usize) {
    let started = Instant::now();
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(90)))
        .unwrap();
    write!(socket, "GET {path} HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).unwrap();
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let header = String::from_utf8_lossy(&response[..split]);
    assert!(
        header.starts_with("HTTP/1.1 200") || header.starts_with("HTTP/1.0 200"),
        "{path}: {header}"
    );
    let timing = header
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("server-timing:"))
        .unwrap()
        .to_owned();
    println!(
        "{path}: {elapsed:.3} ms; {timing}; bytes={}",
        response.len() - split - 4
    );
    (elapsed, timing, response.len() - split - 4)
}

fn report(label: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    println!(
        "{label} p50={:.3} p95={:.3} max={:.3} ms",
        crate::stats::percentile(&times, 50),
        crate::stats::percentile(&times, 95),
        times.last().unwrap()
    );
}

fn burst(address: &str, slow: bool) {
    // The jobs read uses one of the 32 ordinary HTTP slots, not an extra slot.
    const READS: usize = 32;
    let barrier = Barrier::new(READS);
    let times = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(READS);
        for n in 0..READS {
            let barrier = &barrier;
            handles.push(scope.spawn(move || {
                let path = if slow && n == READS - 1 {
                    "/api/v1/jobs"
                } else if n % 2 == 0 {
                    "/api/v1/queue"
                } else {
                    "/api/v1/hosts"
                };
                barrier.wait();
                let (elapsed, timing, _) = read(address, path);
                let handler_ms: f64 = timing
                    .split("total;dur=")
                    .nth(1)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                (path, elapsed, handler_ms)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (_, elapsed, _) in times.iter().filter(|(path, _, _)| *path == "/api/v1/jobs") {
        println!("jobs: {elapsed:.3} ms");
    }
    for path in ["/api/v1/queue", "/api/v1/hosts"] {
        let handlers = times
            .iter()
            .filter(|(name, _, _)| *name == path)
            .map(|(_, _, handler)| *handler)
            .collect();
        report(&format!("{path} handler"), handlers);
    }
    let fast_reads = times
        .into_iter()
        .filter(|(path, _, _)| *path != "/api/v1/jobs")
        .map(|(_, elapsed, _)| elapsed)
        .collect();
    report(&format!("burst slow={slow}"), fast_reads);
}

#[test]
#[ignore = "measurement: run with --run-ignored"]
#[expect(
    clippy::too_many_lines,
    reason = "the measurement owns both service lifetimes and cleanup"
)]
fn trivial_reads_under_a_busy_observe_loop_report_their_times() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='4GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let idle_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let idle_root = std::fs::canonicalize(idle_dir.path()).unwrap();
    let idle_http =
        crate::http::HttpServer::bind("127.0.0.1:0", &idle_root, "idle-fixture").unwrap();
    let idle_address = idle_http.address();
    let idle_stop = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &idle_root,
                config.clone(),
                wrq_runner::RunnerConfig {
                    host: "idle-fixture".into(),
                    ..Default::default()
                },
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(60),
                &idle_stop,
                None,
                Some(idle_http),
            )
        });
        crate::service_tests::wait_recovered(&idle_root);
        println!("idle single read:");
        read(&idle_address, "/api/v1/queue");
        idle_stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
    });
    crate::model::TEST_ENDED_KEPT.store(5000, Ordering::Relaxed);
    let jobs = seed_ledger(&root, &config, 5000);
    let runner_config = wrq_runner::RunnerConfig {
        host: "latency-fixture".into(),
        ..Default::default()
    };
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, "latency-fixture").unwrap();
    let address = http.address();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let result = std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                runner_config.clone(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(60),
                &stop,
                None,
                Some(http),
            )
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::service_tests::wait_recovered(&root);
            let started = Instant::now();
            loop {
                let input = format!(
                    "{}\n",
                    serde_json::to_string(&crate::Request::new("ls")).unwrap()
                );
                let mut output = Vec::new();
                crate::proxy(&root, "ls", std::io::Cursor::new(input), &mut output).unwrap();
                let reply: crate::Response = serde_json::from_slice(&output).unwrap();
                let running = reply
                    .jobs
                    .iter()
                    .filter(|job| job.phase == wrq_runner::Phase::Running)
                    .count();
                if running > 0 {
                    println!("running jobs: {running}; total jobs: {}", reply.jobs.len());
                    break;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(120),
                    "no jobs running"
                );
                wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
            }
            println!("busy single read:");
            read(&address, "/api/v1/queue");
            burst(&address, false);
            burst(&address, true);
        }));
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        result
    });
    let runner = wrq_runner::Runner::new(root.join("attempts"), runner_config).unwrap();
    for job in jobs {
        let _result = runner.cancel(&job.attempt_id());
    }
    let _calls = fake.calls();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
