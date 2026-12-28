/// A clock that only moves when the wait sleeps, so a 60 s wait runs in no time.
struct Virtual(std::cell::Cell<Duration>);

impl wait::Clock for Virtual {
    fn elapsed(&self) -> Duration {
        self.0.get()
    }

    fn pause(&self, step: Duration) {
        self.0.set(self.0.get() + step);
    }
}

/// Fake Docker: `docker stats` fails the way a busy daemon makes it fail until `after`, then answers.
fn fake_stats(clock: &Virtual, after: Duration) -> Result<&'static str, wrq_runner::Error> {
    if clock.0.get() < after {
        return Err(wrq_runner::Error::Docker(
            "docker stats --no-stream --format {{json .}} abc: timeout waiting for stats".into(),
        ));
    }
    Ok("stats")
}

/// A short fixed bound of the kind the tests used before this change.
const OLD_BOUND: Duration = Duration::from_secs(15);

#[test]
fn a_stats_reply_after_30s_passes_the_ceiling_and_failed_the_old_bound() {
    let late = Duration::from_secs(30);
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let old = wait::until(&clock, "stats", OLD_BOUND, || {
        wait::busy_host(fake_stats(&clock, late))
    });
    assert!(old.unwrap_err().contains("last seen: docker stats"));
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let reply = wait::until(&clock, "stats", wait::CEILING, || {
        wait::busy_host(fake_stats(&clock, late))
    });
    assert_eq!(reply, Ok("stats"));
}

#[test]
fn an_outcome_after_60s_passes_the_ceiling_and_failed_the_old_bound() {
    let seen = |clock: &Virtual| {
        if clock.0.get() < Duration::from_secs(60) {
            Err(format!("phase Running after {}s", clock.0.get().as_secs()))
        } else {
            Ok("Failed(23)")
        }
    };
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let old = wait::until(&clock, "an outcome", Duration::from_secs(20), || {
        seen(&clock)
    });
    assert_eq!(
        old.unwrap_err(),
        "gave up after 20s waiting for an outcome; last seen: phase Running after 20s"
    );
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let outcome = wait::until(&clock, "an outcome", wait::CEILING, || seen(&clock));
    assert_eq!(outcome, Ok("Failed(23)"));
}

#[test]
fn a_stats_fault_that_outlasts_the_ceiling_names_what_was_awaited() {
    let clock = Virtual(std::cell::Cell::new(Duration::ZERO));
    let failure = wait::until(&clock, "a docker stats reply", wait::CEILING, || {
        wait::busy_host(fake_stats(&clock, Duration::MAX))
    })
    .unwrap_err();
    assert!(failure.starts_with("gave up after 120s waiting for a docker stats reply"));
    assert!(failure.ends_with("timeout waiting for stats"), "{failure}");
}

#[test]
#[should_panic(expected = "no such container")]
fn a_fault_that_is_not_a_busy_host_fails_at_once() {
    let fault = wrq_runner::Error::Docker("docker inspect abc: no such container".into());
    let _ = wait::busy_host::<(), _>(Err(fault));
}

/// A pool job gets the pool's cpuset and its hard CPU quota.
#[test]
fn a_test_job_in_the_pool_runs_with_the_pool_cpuset_and_hard_quota() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 60");
    let share = wrq_core::TestsShare {
        ids: (16..32).collect(),
        cpus: 1,
        lent: false,
    };
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[],
            tests_pool: Some(&share),
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
        })
        .unwrap();
    let ids = runner.resources("acceptance").unwrap();
    let inspect = docker(&["inspect", ids.first().unwrap()]);
    let value: serde_json::Value = serde_json::from_str(&inspect).unwrap();
    let host = &value[0]["HostConfig"];
    assert_eq!(host["CpusetCpus"], "16-31");
    assert_eq!(host["NanoCpus"], 1_000_000_000);
    cancel_patiently(&runner, "acceptance");
}

#[test]
fn docker_per_project_volumes_are_isolated_unless_declared_shared() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, base_runner, mut job) = fixture("true");
    let mut cfg = base_runner.config().clone();
    cfg.shared_volumes = vec!["shared-cache".into()];
    let runner = Runner::new(dir.path().join("attempts"), cfg).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    volumes: ['pnpm-store:/pnpm', 'shared-cache:/shared']\nvolumes:\n  pnpm-store: {}\n  shared-cache: {}\n",
    )
    .unwrap();
    job.volumes = vec!["pnpm-store".into(), "shared-cache".into()];
    for (id, project) in [("job-a", "Alpha/Repo"), ("job-b", "Beta")] {
        runner
            .start(RunRequest {
                id,
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project,
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while runner.poll(id).unwrap().phase != Phase::Ended {
            assert!(std::time::Instant::now() < deadline);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        assert_eq!(runner.attempt(id).unwrap().outcome, Some(Outcome::Passed));
    }
    let vols: std::collections::BTreeSet<String> = docker(&["volume", "ls", "--quiet"])
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(vols.contains("wrq-vol-alpha-repo-pnpm-store"), "{vols:?}");
    assert!(vols.contains("wrq-vol-beta-pnpm-store"), "{vols:?}");
    assert!(vols.contains("shared-cache"), "{vols:?}");
    assert!(!vols.contains("pnpm-store"), "{vols:?}");
    for v in [
        "wrq-vol-alpha-repo-pnpm-store",
        "wrq-vol-beta-pnpm-store",
        "shared-cache",
    ] {
        docker(&["volume", "rm", v]);
    }
}
