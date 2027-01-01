fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

const MIB: u64 = 1 << 20;

fn listings(fake: &crate::MockEngine) -> usize {
    fake.calls()
        .iter()
        .filter(|op| op.starts_with("list_containers"))
        .count()
}

#[test]
fn host_cpu_pressure_uses_the_load_snapshot_and_clears_after_a_missing_stat() {
    let _fake = crate::MockEngine::install();
    let dir = tree();
    let proc = dir.path();
    let runner =
        crate::Runner::open(proc.join("attempts"), crate::RunnerConfig::default()).unwrap();
    fs::create_dir(proc.join("pressure")).unwrap();
    fs::write(proc.join("pressure/cpu"), "some avg10=1 avg60=2 total=4\n").unwrap();
    fs::write(proc.join("loadavg"), "6.00 0.00 0.00\n").unwrap();
    fs::write(
        proc.join("stat"),
        "cpu 1\ncpu0 1 0 0 4 0 0 0 0\ncpu3 unreadable\n",
    )
    .unwrap();
    let online = runner.sample_cpu_load(proc);
    fs::remove_file(proc.join("stat")).unwrap();
    runner.sample_cpu_pressure(proc, online);
    assert_eq!(runner.cpu_pressure().map(|p| p.load1_per_cpu), Some(3.0));
    runner.sample_cpu_pressure(proc, runner.sample_cpu_load(proc));
    assert!(runner.cpu_pressure().is_none());
}

#[tokio::test(start_paused = true)]
async fn idle_sampling_reconciles_untracked_containers_even_without_a_stall_limit() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let config = crate::RunnerConfig {
        engine_stall_after: Duration::ZERO,
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    let before = listings(&fake);
    runner.sample_stats();
    assert_eq!(listings(&fake), before + 1, "always reconcile at startup");
    fake.docker(&[
        "create",
        "--name",
        "untracked",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "--label",
        "wrq.job=untracked",
        "alpine:3.20",
    ]);
    fake.join_network("untracked", "stats-test-network", &[]);
    fake.set_memory_use("untracked", MIB);
    let id = crate::docker::inspect(&ids(&["untracked"]))
        .unwrap()
        .remove(0)
        .id;
    let memory = || {
        runner.sampled_job("untracked", std::slice::from_ref(&id)).0[0]
            .1
            .memory
    };
    let idle = listings(&fake);
    for _ in 1..10 {
        tokio::time::advance(Duration::from_secs(1)).await;
        runner.sample_stats();
    }
    assert_eq!(listings(&fake), idle);
    tokio::time::advance(Duration::from_secs(1)).await;
    runner.sample_stats();
    assert_eq!(memory(), MIB);
    fake.set_memory_use("untracked", 2 * MIB);
    runner.sample_stats();
    assert_eq!(memory(), 2 * MIB);
    fake.docker(&["rm", "-f", "untracked"]);
}

#[tokio::test(start_paused = true)]
async fn idle_listing_failure_retries_without_renewing_engine_health() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let limit = Duration::from_secs(4);
    let config = crate::RunnerConfig {
        engine_stall_after: limit,
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    runner.sample_stats();
    let (attempt, attempts) = std::sync::mpsc::channel();
    fake.on_call(move |_, op| {
        op.starts_with("list_containers").then(|| {
            attempt.send(()).unwrap();
            Err(std::io::Error::other("listing failed"))
        })
    });
    let reason = || runner.sampled_job("unlisted", &[]).1;
    tokio::time::advance(Duration::from_secs(1)).await;
    runner.sample_stats();
    assert_eq!(reason(), Some("not sampled yet"));
    tokio::time::advance(Duration::from_secs(1)).await;
    runner.sample_stats();
    assert_eq!(reason(), Some("container listing failed"));
    attempts.try_recv().unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    runner.sample_stats();
    attempts.try_recv().expect("retry every pass after failure");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(runner.engine_poll_stalled(limit), Some(limit));
    fake.clear_hook();
    runner.sample_stats();
    assert_eq!(runner.engine_poll_stalled(limit), None);
    assert_eq!(reason(), Some("not sampled yet"));
}

#[test]
fn idle_sampling_resumes_for_a_recovered_job_but_not_an_expired_poll() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let observed = |age| {
        runner.sampled.poll_inventory.lock().unwrap().insert(
            "recovered".into(),
            crate::runner::PollInventory {
                started: crate::clock::now_unix(),
                observed: Instant::now().checked_sub(age).unwrap(),
                ids: ids(&["container"]),
            },
        );
    };
    runner.sample_stats();
    let before = listings(&fake);
    observed(Duration::ZERO);
    runner.sample_stats();
    assert_eq!(listings(&fake), before + 1);
    observed(crate::runner::POLL_INVENTORY_AGE + Duration::from_secs(1));
    runner.sample_stats();
    assert_eq!(listings(&fake), before + 1);
}

#[test]
fn idle_sampling_tracks_launch_until_cleanup_even_before_containers_appear() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    runner.sample_stats();
    runner.sampled.start("one");
    runner.sampled.start("two");
    runner.sample_stats();
    runner.sampled.finish("one");
    let before = listings(&fake);
    runner.sample_stats();
    assert_eq!(listings(&fake), before + 1, "two is still launching");
    runner.sampled.finish("two");
    runner.sample_stats();
    assert_eq!(listings(&fake), before + 1, "both cleaned");
}

#[tokio::test(start_paused = true)]
async fn forgejo_live_cpu_reading_follows_the_task_across_sample_passes() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.id = "ci-cpu".into();
    attempt.forgejo_cleanup = Some(crate::model::CiTaskCleanup::default());
    attempt.boot_id = crate::runner::boot_id().unwrap();
    attempt.started_ms = crate::runner::now();
    attempt.timeout_ms = 60_000;
    attempt.memory_limit = 1 << 30;
    fs::create_dir(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    for (name, label) in [
        ("one-job", "com.docker.compose.service=job"),
        ("workflow", "wrq.component=ci-task"),
    ] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            label,
            "--label",
            "wrq.job=ci-cpu",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "alpine:3.20",
        ]);
        fake.join_network(name, "forgejo-task-network", &[]);
        fake.set_memory_use(name, 1 << 20);
        fake.set_cpu_usec(name, 0);
    }
    runner.sample_stats(); // The counters need a baseline before there is a CPU rate.
    let mut last = 0;
    for usec in [1_000_000, 2_000_000] {
        crate::clock::record_off_runtime_advance(Duration::from_millis(50));
        tokio::time::advance(Duration::from_millis(50)).await;
        fake.set_cpu_usec("workflow", usec);
        runner.sample_stats();
        runner.poll("ci-cpu").unwrap();
        let usage = runner.poll_snapshot("ci-cpu").unwrap().usage;
        assert!(
            usage.cpu_millis > 0,
            "one-job is idle; the workflow uses CPU"
        );
        let sample = serde_json::to_value(usage).unwrap();
        let at = sample["cpu_sampled_at_ms"].as_u64().expect("measured CPU");
        assert!(at > last);
        last = at;
    }
    let task = crate::docker::inspect(&ids(&["workflow"]))
        .unwrap()
        .remove(0);
    let group = fake
        .cgroup_root()
        .join(format!("system.slice/docker-{}.scope", task.id));
    fs::remove_file(group.join("cpu.stat")).unwrap();
    fake.set_cpu_usec("one-job", 1_000_000);
    crate::clock::record_off_runtime_advance(Duration::from_millis(50));
    tokio::time::advance(Duration::from_millis(50)).await;
    runner.sample_stats();
    runner.poll("ci-cpu").unwrap();
    let usage = runner.poll_snapshot("ci-cpu").unwrap().usage;
    let partial_at = usage.cpu_sampled_at_ms;
    let reason = usage.cpu_reading_reason;
    fs::remove_file(group.join("memory.current")).unwrap();
    runner.sample_stats();
    runner.poll("ci-cpu").unwrap();
    let missing = runner
        .poll_snapshot("ci-cpu")
        .unwrap()
        .usage
        .cpu_reading_reason;
    let last_live = runner.live_reading("ci-cpu").unwrap();
    let one_job = crate::docker::inspect(&ids(&["one-job"]))
        .unwrap()
        .remove(0);
    fs::remove_file(
        fake.cgroup_root()
            .join(format!("system.slice/docker-{}.scope/cpu.stat", one_job.id)),
    )
    .unwrap();
    runner.sample_stats();
    let retained = runner.live_reading("ci-cpu");
    for name in ["workflow", "one-job"] {
        fake.docker(&["rm", "-f", name]);
    }
    assert!(
        partial_at > Some(last),
        "the one-job still supplies a fresh CPU rate"
    );
    assert_eq!(
        reason.as_deref(),
        Some("container workflow has no CPU rate: CPU counter unavailable")
    );
    assert_eq!(
        missing.as_deref(),
        Some("container workflow has no CPU rate: cgroup unreadable or gone")
    );
    let retained = retained.expect("a pass without a CPU rate must retain the last reading");
    assert_eq!(retained.at_ms, last_live.at_ms);
    assert!(retained.reason.unwrap().contains("no CPU rate"));
}

#[test]
fn slow_job_does_not_hold_the_other_reading() {
    use crate::stats::{Sampled, Sampler, Tree};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    };
    struct Slow {
        id: String,
        delay: Arc<AtomicBool>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl Sampler for Slow {
        fn read(&self, ids: &[String], _: &mut Tree) -> Vec<(String, Reading)> {
            if self.delay.load(Ordering::Relaxed) && ids.contains(&self.id) {
                let _released = self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(4));
            }
            ids.iter()
                .map(|id| {
                    (
                        id.clone(),
                        Reading {
                            cpu_sampled_at: Some(crate::clock::now_unix()),
                            ..Reading::default()
                        },
                    )
                })
                .collect()
        }
    }
    let fake = crate::MockEngine::install();
    let root = tree();
    let mut runner =
        crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let label = format!("wrq.runner={}", runner.instance());
    for name in ["slow", "fast"] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            &label,
            "--label",
            &format!("wrq.job={name}"),
            "alpine:3.20",
        ]);
        fake.join_network(name, "stats-test-network", &[]);
    }
    let listed = crate::docker::running_jobs(runner.instance()).unwrap();
    let container_id = |job: &str| listed.iter().find(|c| c.job == job).unwrap().id.clone();
    let (release, blocked) = mpsc::channel();
    let delay = Arc::new(AtomicBool::new(false));
    runner.sampled = Sampled::new(Box::new(Slow {
        id: container_id("slow"),
        delay: Arc::clone(&delay),
        release: Mutex::new(blocked),
    }));
    let sample = |id: &str| runner.sampled_job(id, &[container_id(id)]);
    let initial = sample("slow").1;
    runner.sample_stats();
    let last_slow = sample("slow").0[0].1.cpu_sampled_at.unwrap();
    delay.store(true, Ordering::Relaxed);
    runner.sample_stats();
    assert_eq!(sample("slow").1, Some("read timed out"));
    assert_eq!(
        sample("slow").0[0].1.cpu_sampled_at,
        Some(last_slow),
        "retain the timed-out job's last reading"
    );
    runner.sample_stats();
    assert_eq!(sample("slow").1, Some("sampler busy"));
    let fast = sample("fast").0[0].1.cpu_sampled_at.unwrap();
    let now = crate::clock::now_unix();
    assert!(fast > last_slow);
    assert!(
        now.saturating_duration_since(fast) < Duration::from_secs(2),
        "the healthy job stays current"
    );
    release.send(()).unwrap();
    runner.sample_stats();
    let recovered = sample("slow");
    let fast = sample("fast").0[0].1.cpu_sampled_at.unwrap();
    fake.on_call(|_, op| {
        if op.starts_with("list_containers") {
            return Some(Err(std::io::Error::other("listing failed")));
        }
        None
    });
    runner.sample_stats();
    assert!(sample("fast").0[0].1.cpu_sampled_at >= Some(fast));
    assert_eq!(sample("fast").1, None);
    assert_eq!(
        runner.sampled_job("unlisted", &[]).1,
        Some("container listing failed")
    );
    fake.clear_hook();
    for name in ["slow", "fast"] {
        fake.docker(&["rm", "-f", name]);
    }
    runner.sample_stats();
    assert_eq!(
        sample("fast").1,
        Some("container gone from sampler listing")
    );
    assert!(
        recovered.0[0].1.cpu_sampled_at > Some(last_slow),
        "publish the late result"
    );
    assert_eq!(recovered.1, None);
    assert_eq!(initial, Some("not sampled yet"));
}

#[test]
fn a_stalled_listing_does_not_freeze_known_jobs() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let label = format!("wrq.runner={}", runner.instance());
    for name in ["first", "second"] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            &label,
            "--label",
            &format!("wrq.job={name}"),
            "alpine:3.20",
        ]);
        fake.join_network(name, "stats-test-network", &[]);
        fake.set_memory_use(name, 1 << 20);
        fake.set_cpu_usec(name, 0);
    }
    let listed = crate::docker::running_jobs(runner.instance()).unwrap();
    let times = || {
        listed
            .iter()
            .map(|c| {
                runner.sampled_job(&c.job, std::slice::from_ref(&c.id)).0[0]
                    .1
                    .cpu_sampled_at
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    runner.sample_stats();
    runner.sample_stats();
    let before = times();
    fake.on_call(|_, op| {
        if op.starts_with("list_containers") {
            crate::clock::sleep_blocking(Duration::from_secs(3));
        }
        None
    });
    let start = Instant::now();
    runner.sample_stats();
    runner.sample_stats();
    let elapsed = start.elapsed();
    let after = times();
    for name in ["first", "second"] {
        fake.docker(&["rm", "-f", name]);
    }
    assert!(
        elapsed < Duration::from_secs(2),
        "the listing stalled the pass for {elapsed:?}"
    );
    assert!(after
        .iter()
        .zip(before)
        .all(|(&after, before)| after > before));
    assert!(
        after
            .iter()
            .all(|&at| crate::clock::now_unix().saturating_duration_since(at)
                < Duration::from_secs(2))
    );
}
