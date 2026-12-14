//! The runner's own memory must depend on the jobs it runs, not on those that ended. A
//! service with the page open (the page asks for the job list, the hosts and the status every few
//! seconds, while the runner's maintenance polls every attempt on disk) is measured with 100 ended
//! jobs and with 200, each in a process of its own, because what a process once held it keeps.
//! Both on the fake Docker. Linux only: they read `/proc`.
#![cfg(target_os = "linux")]
use crate::{level_facts_tests::attempt_after, Coordinator, Request, SqliteStore, Store};
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MIB: u64 = 1 << 20;

/// The environment variable that makes [`scenario`] run: the number of ended jobs.
const ENDED: &str = "WRQ_MEMORY_ENDED";
/// How long the page is polled, in seconds, and the paths it asks for, separated by commas: set
/// them to run [`scenario`] by hand and see which request takes what.
const POLL_SECS: &str = "WRQ_MEMORY_SECS";
const PATHS: &str = "WRQ_MEMORY_PATHS";
/// The lines of output of each ended job's attempt on disk, and the seconds between the runner's
/// maintenance passes (a minute's worth of them a few seconds apart); a run by hand may set both.
const LOG_LINES: &str = "WRQ_MEMORY_LOG_LINES";
const MAINTAIN_SECS: &str = "WRQ_MEMORY_MAINTAIN";

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |text| text.parse().unwrap())
}

/// What a process of [`scenario`] reports about itself, in bytes.
#[derive(Debug)]
struct Memory {
    resident: u64,
    peak: u64,
    /// The anonymous part of the resident memory: the heap and the thread stacks.
    anon: u64,
}

/// Run [`scenario`] with `ended` ended jobs in a process of its own and read what it reports.
fn measure(ended: usize) -> Memory {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "e2e_memory_tests::scenario",
            "--nocapture",
        ])
        .env(ENDED, ended.to_string())
        .env(POLL_SECS, "2")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "the scenario failed: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("MEMORY "))
        .unwrap_or_else(|| panic!("the scenario reported no memory: {text}"));
    let field = |name: &str| -> u64 {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(name))
            .unwrap()
            .parse()
            .unwrap()
    };
    Memory {
        resident: field("resident="),
        peak: field("peak="),
        anon: field("anon="),
    }
}

/// With the test-only cap of 50, compare 100 and 200 ended jobs while polling for 2 s.
/// The 12 MiB band accommodates retained allocator memory from loading the larger ledger; without
/// the cap the extra 100 jobs increased the peak by 18 MiB in a local run. Each service starts and polls a
/// real ledger and attempt files; its real-time window and service startup put it in e2e.
#[test]
fn the_peak_memory_after_200_ended_jobs_is_within_a_band_of_that_after_100() {
    let (half, full) = std::thread::scope(|scope| {
        let half = scope.spawn(|| measure(100));
        let full = scope.spawn(|| measure(200));
        (half.join().unwrap(), full.join().unwrap())
    });
    eprintln!("100 ended jobs: {half:?}\n200 ended jobs: {full:?}");
    assert!(
        full.peak < half.peak + 12 * MIB,
        "100 ended jobs: {} MiB at the peak, 200: {} MiB",
        half.peak / MIB,
        full.peak / MIB
    );
}

/// Ask for `path` and read the answer to its end.
fn get(address: &str, path: &str) {
    if let Ok(mut socket) = std::net::TcpStream::connect(address) {
        let _written = socket.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: wrq\r\nConnection: close\r\n\r\n").as_bytes(),
        );
        let _read = socket.read_to_end(&mut Vec::new());
    }
}

/// The ledger under `root`: three running jobs and `ended` ended ones, each with a snapshot of its
/// attempt and its log in the runner's directory. Returns the running jobs.
fn seed(root: &std::path::Path, config: &wrq_core::HostConfig, ended: usize) -> Vec<crate::Job> {
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    for id in ["job-1", "job-2", "job-3"] {
        let mut request = Request::new("submit");
        let mut submission = crate::coordinator_tests::submission();
        submission.id = id.into();
        submission.lease = None;
        submission.job_file = submission
            .job_file
            .replace("timeout='5s'", "timeout='600s'");
        submission
            .job_file
            .push_str("\ncommand=['sh','-c','echo started; sleep 600']\n");
        request.submission = Some(submission);
        coordinator.handle(&request, 0).unwrap();
        std::fs::write(
            coordinator.state.jobs[id].tree.join("compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n",
        )
        .unwrap();
    }
    let running: Vec<_> = coordinator.state.jobs.values().cloned().collect();
    crate::runner_use_tests::ended_jobs(&mut coordinator, ended, (60, 120));
    // The page's job list counts the lines of every job's snapshot, ended ones too.
    let log: Vec<_> = (1..=number(LOG_LINES, 100))
        .map(|sequence| {
            serde_json::json!({
                "sequence": sequence, "newline": true, "timestamp_ms": sequence, "service": "job",
                "stream": "Stdout",
                "text": "test result line of a typical cargo test output, with some words in it"
            })
        })
        .collect();
    for id in coordinator
        .state
        .jobs
        .keys()
        .filter(|id| id.starts_with("ended-"))
    {
        let mut attempt = serde_json::to_value(attempt_after(id, 0, &[])).unwrap();
        attempt["phase"] = "Ended".into();
        attempt["cleaned"] = true.into();
        attempt["log"] = log.clone().into();
        attempt["next_log_sequence"] = (number(LOG_LINES, 100) + 1).into();
        let directory = root.join("attempts").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("state.json"),
            serde_json::to_vec(&attempt).unwrap(),
        )
        .unwrap();
    }
    coordinator.store.save(&coordinator.state).unwrap();
    running
}

/// A service with `WRQ_MEMORY_ENDED` ended jobs and three running ones, the page open on it, then
/// what the process holds: printed as a `MEMORY` line for [`measure`].
#[test]
#[ignore = "run by the test above in a process of its own, with WRQ_MEMORY_ENDED set"]
fn scenario() {
    let ended = match std::env::var(ENDED) {
        Ok(value) => value.parse::<usize>().unwrap(),
        Err(std::env::VarError::NotPresent) => {
            eprintln!("scenario is a child of the memory band test; {ENDED} is unset");
            return;
        }
        Err(error) => panic!("invalid {ENDED}: {error}"),
    };
    crate::model::TEST_ENDED_KEPT.store(50, Ordering::Relaxed);
    let secs: u64 = std::env::var(POLL_SECS).map_or(6, |text| text.parse().unwrap());
    let paths =
        std::env::var(PATHS).unwrap_or_else(|_| "/api/v1/status,/api/v1/jobs,/api/v1/hosts".into());
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='4GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let running = seed(&root, &config, ended);
    let runner_config = wrq_runner::RunnerConfig {
        host: format!("memory-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &runner_config.host).unwrap();
    let address = http.address();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let memory = std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                runner_config.clone(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(number(MAINTAIN_SECS, 2)),
                &stop,
                None,
                Some(http),
            )
        });
        crate::service_tests::wait_recovered(&root);
        let started = Instant::now();
        while !crate::runner_use_tests::three_run(&root) {
            assert!(started.elapsed() < Duration::from_secs(60), "never ran");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        // The peak counts from here: what the start took to load the ledger is not what the page asks.
        std::fs::write("/proc/self/clear_refs", "5").expect("the peak can be reset");
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(secs) {
            for path in paths.split(',') {
                get(&address, path);
            }
            wrq_runner::clock::sleep_blocking(Duration::from_millis(500));
        }
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let memory = Memory {
            resident: crate::usage::kib_field(&status, "VmRSS:").unwrap(),
            peak: crate::usage::kib_field(&status, "VmHWM:").unwrap(),
            anon: crate::usage::kib_field(&status, "RssAnon:").unwrap(),
        };
        let _calls = docker.calls().len();
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        memory
    });
    println!(
        "MEMORY resident={} peak={} anon={}",
        memory.resident, memory.peak, memory.anon
    );
    let runner = wrq_runner::Runner::new(root.join("attempts"), runner_config).unwrap();
    for job in running {
        runner.cancel(&job.attempt_id()).unwrap();
    }
}
