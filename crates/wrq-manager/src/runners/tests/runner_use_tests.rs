//! What the runner costs while it sits nearly idle with a long ledger: the job list is
//! answered from 2,000 ended jobs without the cost growing past stated bounds, and a service with
//! 1,337 ended jobs and 3 running ones stays under 100 MiB of anonymous RSS and 3 percent CPU
//! (25 percent in a debug build). Both use fake Docker and read Linux `/proc`.
use crate::{level_facts_tests::attempt_after, Manager, SqliteStore};
#[cfg(target_os = "linux")]
use crate::{Request, Store};
#[cfg(target_os = "linux")]
use std::{
    os::unix::fs::PermissionsExt as _,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use wrq_runner::{LevelRecord, Outcome, Phase};

#[cfg(target_os = "linux")]
#[path = "runner_use_e2e_tests.rs"]
mod e2e_runner_use;

#[cfg(target_os = "linux")]
const MIB: u64 = 1 << 20;

/// `count` ended jobs in the ledger, each as heavy as the profile found a real one (about 8 KB of
/// state: the job file, the attempt, a level series of 12 and a resource series of 12). With 60
/// levels and 120 samples each is 34 KB, as the owner's ledger of 1,427 jobs (53 MB) was.
pub(crate) fn ended_jobs(
    coordinator: &mut Manager<SqliteStore>,
    count: usize,
    (levels, samples): (u64, u64),
) {
    let series: Vec<LevelRecord> = (1..=levels)
        .map(|depth| crate::level_facts_tests::record("level", depth))
        .collect();
    let mut template = coordinator.state.jobs["job-1"].clone();
    template.phase = Phase::Ended;
    template.outcome = Some(Outcome::Passed);
    template.ended_ms = Some(2000);
    let mut status = crate::AttemptStatus::from(&attempt_after("job-1", 0, &series));
    status.level_series.clone_from(&series);
    status.series = (0..samples)
        .map(|at| crate::ResourceSample {
            containers: std::collections::BTreeMap::new(),
            timestamp_ms: at,
            cpu_millis: at,
            memory: at,
        })
        .collect();
    template.attempt = Some(status);
    for number in 0..count {
        let id = format!("ended-{number}");
        let mut job = template.clone();
        job.id.clone_from(&id);
        coordinator.state.jobs.insert(id, job);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn queue_publication_with_6900_ended_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    crate::model::TEST_ENDED_KEPT.store(7_000, Ordering::Relaxed);

    let forge = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let token = root.join("token");
    std::fs::write(&token, "fake-token").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = crate::forgejo_ci_tests::host(
        &format!("http://{}", forge.server_addr()),
        token.to_str().unwrap(),
        "/cfg",
    );
    let mut coordinator = Manager::open(
        SqliteStore::open(std::path::Path::new(":memory:")).unwrap(),
        root,
        config,
        120_000,
    )
    .unwrap();
    let mut submission = crate::fixtures::container_submission("job-1").unwrap();
    submission.lease = None;
    crate::fixtures::submit(&mut coordinator, submission, 1000).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.record_admission(&admission, None, None);
    let mut ended = job.clone();
    job.phase = Phase::Running;
    job.attempt = Some(crate::AttemptStatus::from(&attempt_after("job-1", 0, &[])));
    // Retained jobs need their admission and terminal record, not an attempt's samples.
    ended.phase = Phase::Ended;
    ended.outcome = Some(Outcome::Passed);
    ended.ended_ms = Some(2000);
    for n in 0..6_900 {
        ended.id = format!("ended-{n}");
        coordinator
            .state
            .jobs
            .insert(ended.id.clone(), ended.clone());
    }

    let snapshots = crate::http::ListSnapshots::shared("fixture");
    coordinator.list_snapshots = Some(snapshots.clone());
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let read = || {
        let snapshots = snapshots.lock().unwrap();
        (
            snapshots.publications,
            snapshots.snapshot.load_full().unwrap(),
        )
    };
    let (initial_count, before) = read();

    let mut poller = coordinator.forge.poller();
    poller.step(&mut coordinator, crate::service::now());
    let pending_poll = forge
        .recv_timeout(Duration::from_secs(5))
        .expect("fixture Forgejo server stopped receiving requests")
        .expect("fixture Forgejo poll did not reach the server");

    // Feed the finished attempt at the same boundary as the Forgejo conclusion collector.
    // There is no regular end-of-pass publish here to hide a missed settlement publication.
    coordinator
        .observed("job-1", Ok(finished_attempt()), false)
        .unwrap();
    let (count, after) = read();

    drop(pending_poll);
    poller.finish();

    let epoch = wrq_core::UnixMillis::default();
    assert_eq!(before.drain.as_ref().unwrap().at(epoch).jobs[0].id, "job-1");
    assert_eq!(after.jobs.len(), 6_901);
    assert_eq!(count - initial_count, 1, "settlement must publish once");
    assert!(after.drain.as_ref().unwrap().at(epoch).jobs.is_empty());
    let client_job = after
        .client_jobs
        .iter()
        .find(|job| job.id == "job-1")
        .unwrap();
    assert_eq!(client_job.phase, Phase::Ended);
    let page_job = after.jobs["job-1"].as_ref().as_ref().unwrap();
    assert_eq!(serde_json::to_value(page_job).unwrap()["state"], "ended");
}

#[cfg(target_os = "linux")]
fn finished_attempt() -> wrq_runner::Attempt {
    let mut end = attempt_after("job-1", 0, &[]);
    end.phase = Phase::Ended;
    end.outcome = Some(Outcome::Passed);
    end.cleaned = true;
    end.ended_ms = Some(crate::service::now());
    end
}

#[cfg(target_os = "linux")]
#[test]
fn service_publishes_forgejo_conclusion_before_end_of_pass() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = crate::fixtures::basic(&root)
        .unwrap()
        .state
        .ledger
        .config()
        .clone();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let published = std::sync::Arc::clone(&snapshots.lock().unwrap().snapshot);
    let (entered, parked) = std::sync::mpsc::channel();
    let (resume, release) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let snapshot = std::thread::scope(|scope| {
        let shutdown = &stop;
        let service = scope.spawn(move || {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig {
                    host: "fixture".into(),
                    ..Default::default()
                },
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                shutdown,
                None,
                None,
                20,
                None,
                Some(snapshots),
                Some(crate::service::LoopPause {
                    fixture: Some(Box::new(|coordinator| {
                        coordinator.state.ledger.admit_next().unwrap();
                        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                        job.phase = Phase::Running;
                        job.attempt =
                            Some(crate::AttemptStatus::from(&attempt_after("job-1", 0, &[])));
                        coordinator.forgejo_ends.insert(
                            "job-1".into(),
                            std::thread::spawn(|| Ok(finished_attempt())),
                        );
                    })),
                    after_end: Some("job-1"),
                    entered,
                    release,
                }),
            )
        });
        let settled = parked.recv_timeout(Duration::from_secs(3));
        let snapshot = published.load_full();
        stop.store(true, Ordering::Relaxed);
        drop(resume);
        service.join().unwrap().unwrap();
        settled.expect("service did not collect the Forgejo conclusion");
        snapshot.unwrap()
    });
    assert_eq!(
        snapshot.client_jobs[0].phase,
        Phase::Ended,
        "settlement must publish before the regular end-of-pass publication"
    );
}

/// The median `ls` answer for 2,000 ended jobs takes less than 2 s. Across 20 calls on
/// this thread, peak live allocations stay below 20 MiB and no bytes are retained once
/// the replies are dropped.
#[cfg(target_os = "linux")]
#[test]
fn the_job_list_of_2000_ended_jobs_is_answered_within_its_bounds() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    ended_jobs(&mut coordinator, 2000, (12, 12));
    let state_bytes = serde_json::to_vec(&coordinator.state).unwrap().len() as u64;
    assert!(
        state_bytes > 10 * MIB && state_bytes < 30 * MIB,
        "a fixture as heavy as the real ledger: {state_bytes}"
    );
    let mut times = Vec::with_capacity(20);
    let request = Request::new("ls");
    // Count live bytes for the synchronous call path, not pages kept resident by the allocator.
    let allocations = crate::allocation_tests::start();
    for tick in 0..20 {
        let started = Instant::now();
        let reply = coordinator.handle(&request, 5 + tick).unwrap();
        times.push(started.elapsed());
        assert_eq!(reply.jobs.len(), 2001);
    }
    let (peak, retained) = allocations.finish_with_peak();
    eprintln!("list allocations: {peak} peak bytes, {retained} retained bytes");
    times.sort_unstable();
    let median = times[times.len() / 2];
    assert!(
        median < Duration::from_secs(2),
        "median answer took {median:?}"
    );
    assert!(
        u64::try_from(peak).unwrap() < 20 * MIB,
        "list allocated {peak} live bytes at peak"
    );
    assert_eq!(retained, 0, "list replies must not accumulate");
}

/// Measure anonymous RSS separately: the test executable's resident pages vary with the
/// filesystem cache. CPU includes child processes the service has waited for over 15 seconds.
#[cfg(target_os = "linux")]
fn idle_service_window() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='4GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config.clone(),
        120_000,
    )
    .unwrap();
    for id in ["job-1", "job-2", "job-3"] {
        let mut request = Request::new("submit");
        let mut submission = crate::manager_tests::submission();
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
    ended_jobs(&mut coordinator, 1337, (12, 12));
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let runner_config = wrq_runner::RunnerConfig {
        host: format!("idle-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (status, cpu_tenths, calls) = std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                runner_config.clone(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
            )
        });
        crate::service_tests::wait_recovered(&root);
        let started = Instant::now();
        while !three_run(&root) {
            assert!(started.elapsed() < Duration::from_secs(60), "never ran");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        // The count starts once the jobs run: starting them is not being at rest.
        let (cpu_then, at) = (own_cpu_millis(), Instant::now());
        wrq_runner::clock::sleep_blocking(Duration::from_secs(15));
        let used = own_cpu_millis() - cpu_then;
        let cpu_tenths = used * 1000 / u64::try_from(at.elapsed().as_millis()).unwrap();
        let status = std::fs::read_to_string("/proc/self/status");
        let calls = docker.calls().len();
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        (status, cpu_tenths, calls)
    });
    let status = status.unwrap();
    let rss = crate::usage::kib_field(&status, "VmRSS:").unwrap();
    let anon = crate::usage::kib_field(&status, "RssAnon:").unwrap();
    let file = crate::usage::kib_field(&status, "RssFile:").unwrap();
    eprintln!(
        "idle runner: {} KiB resident, {} KiB anonymous, {} KiB file-backed, {cpu_tenths} tenths of a percent CPU",
        rss / 1024, anon / 1024, file / 1024
    );
    assert!(
        anon < 100 * MIB,
        "anonymous RSS {} MiB ({calls} docker calls)",
        anon / MIB
    );
    // A debug build (and the gate's instrumented one) does the same work some ten times slower: its
    // bound still fails the 10 Hz save loop of the profile, which used 12 to 60 percent optimised.
    let allowed = if cfg!(debug_assertions) { 250 } else { 30 };
    assert!(
        cpu_tenths < allowed,
        "CPU {}.{}% ({calls} docker calls)",
        cpu_tenths / 10,
        cpu_tenths % 10
    );
    let runner = wrq_runner::Runner::new(root.join("attempts"), runner_config).unwrap();
    for job in running {
        runner.cancel(&job.attempt_id()).unwrap();
    }
}

/// CPU time of this process and the children it has waited for, in milliseconds.
#[cfg(target_os = "linux")]
fn own_cpu_millis() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    crate::usage::parse(
        &std::fs::read_to_string("/proc/self/status").unwrap(),
        &stat,
    )
    .unwrap()
    .1
}

#[cfg(target_os = "linux")]
pub(crate) fn three_run(root: &std::path::Path) -> bool {
    let input = format!("{}\n", serde_json::to_string(&Request::new("ls")).unwrap());
    let mut output = Vec::new();
    crate::proxy(root, "ls", std::io::Cursor::new(input), &mut output).unwrap();
    let jobs = serde_json::from_slice::<crate::Response>(&output)
        .unwrap()
        .jobs;
    jobs.iter()
        .filter(|job| job.phase == Phase::Running)
        .count()
        == 3
}
