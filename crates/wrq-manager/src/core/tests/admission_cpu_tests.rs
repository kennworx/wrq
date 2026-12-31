use crate::admission_cpu::{measured_cpu, refresh_running};
use crate::run_figures::{FiguresKey, RunFigures};
use crate::sample_store::{ContainerId, Sample, SampleStore};
use std::time::Duration;
use wrq_core::{CpuPercentile, HostConfig, JobId, UnixMillis};

fn figures(median: f64, p90: f64, peak: f64) -> RunFigures {
    RunFigures {
        cpu_mean: median,
        cpu_median: median,
        cpu_p90: p90,
        cpu_peak: peak,
        memory_peak: 0,
        throttled_usec: 0,
        contended_share: None,
        frozen_usec: 0,
        memory_summed: false,
    }
}

// r[verify sched.cpu-estimate]
#[test]
fn measured_cpu_needs_three_runs_and_caps_at_the_declaration() {
    let history = [
        figures(0.5, 1.0, 4.0),
        figures(1.0, 2.0, 5.0),
        figures(2.0, 3.0, 6.0),
    ];
    assert_eq!(measured_cpu(&history[..2], CpuPercentile::P90, 4, 3), 4000);
    assert_eq!(measured_cpu(&history, CpuPercentile::P90, 4, 3), 2000);
    assert_eq!(measured_cpu(&history, CpuPercentile::Median, 4, 3), 1000);
    assert_eq!(measured_cpu(&history, CpuPercentile::Peak, 4, 3), 4000);
    assert_eq!(measured_cpu(&history[..2], CpuPercentile::P90, 4, 2), 1500);
}

fn load_sample() -> Sample {
    Sample {
        container: ContainerId {
            container_id: "main".into(),
            job_id: "job-1".into(),
        },
        ts_ms: 0,
        cpu_usage: 0.2,
        memory_usage: 0,
        interval_ms: Some(10_000),
        reading_count: Some(10),
        cpu_max: Some(0.75),
        memory_max: None,
        job_name: None,
        source_project: None,
        kind: None,
        host: None,
        pool: None,
        service: None,
        cpu_throttled_usec: None,
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: None,
        final_sample: false,
    }
}

#[test]
fn quiet_load_reads_ignore_old_and_unrelated_container_samples() {
    use crate::sample_store::SAMPLE_LOOKUP_STEPS;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let mut samples: Vec<_> = (0..7_000)
        .map(|n| {
            let mut sample = load_sample();
            sample.container.container_id = format!("old-{n}");
            sample
        })
        .collect();
    samples.extend((5..=10).map(|n| Sample {
        ts_ms: n * 10_000,
        ..load_sample()
    }));
    let mut exited = load_sample();
    exited.container.container_id = "exited-sidecar".into();
    exited.ts_ms = 80_000;
    exited.cpu_max = Some(2.0);
    exited.final_sample = true;
    samples.push(exited);
    for job in 0..96 {
        let job = format!("concurrent-{job}");
        samples.extend((2..=10).map(|n| {
            let mut sample = load_sample();
            sample.container.job_id.clone_from(&job);
            sample.ts_ms = n * 10_000;
            sample
        }));
    }
    store.write_batch(&samples).unwrap();
    for (profile, expected) in [(false, None), (true, Some((2750, true)))] {
        SAMPLE_LOOKUP_STEPS.set(0);
        for tick in 0..10 {
            assert_eq!(
                crate::admission_cpu::attempt_load(
                    Some(&store),
                    "job-1",
                    Some(&["main".into()]),
                    UnixMillis::from_millis(100_000 + tick),
                    profile
                ),
                (Some(200), expected)
            );
        }
        let steps = SAMPLE_LOOKUP_STEPS.get();
        assert!(
            steps < 5_000,
            "ten quiet reads used {steps} SQLite VM steps (profile={profile})"
        );
    }
}

#[test]
fn recent_samples_preserve_signed_bounds_and_clamp_large_epochs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let recent = crate::admission_cpu::recent_samples_at;
    let window = Duration::from_secs(30);
    let (_, from) = recent(&store, "job-1", UnixMillis::from_millis(1), window).unwrap();
    assert_eq!(from, -29_999);
    let (_, from) = recent(&store, "job-1", UnixMillis::from_millis(u64::MAX), window).unwrap();
    assert_eq!(from, i64::MAX - 30_000);
}

// r[verify sched.load-entry]
#[test]
fn load_usage_window_distinguishes_complete_gapped_and_stale_samples() {
    let mut samples: Vec<_> = (1..=6)
        .map(|n| Sample {
            ts_ms: n * 10_100,
            ..load_sample()
        })
        .collect();
    let usage = crate::admission_cpu::load_usage_window;
    let main = ["main".into()];
    let both = ["main".into(), "sidecar".into()];
    let mut bursts = samples.clone();
    bursts[2].cpu_max = Some(6.0);
    let mut sidecar_bursts = bursts.clone();
    for sample in &mut sidecar_bursts {
        sample.container.container_id = "sidecar".into();
    }
    sidecar_bursts[2].cpu_max = Some(0.75);
    sidecar_bursts[4].cpu_max = Some(6.0);
    bursts.extend(sidecar_bursts.clone());
    assert_eq!(usage(&bursts, &both, 65_000), Some((6750, true)));
    sidecar_bursts[2].cpu_max = Some(6.0);
    bursts.truncate(samples.len());
    bursts.extend(sidecar_bursts);
    assert_eq!(usage(&bursts, &both, 65_000), Some((12000, true)));
    assert_eq!(usage(&samples, &main, 75_600), Some((750, true)));
    assert_eq!(usage(&samples, &main, 75_601), None);
    assert_eq!(usage(&samples, &both, 65_000), None);
    assert_eq!(usage(&samples, &[], 65_000), None);
    let mut delayed = samples.clone();
    for sample in &mut delayed[3..] {
        sample.ts_ms += 1_000; // One dropped sampler read.
    }
    assert_eq!(usage(&delayed, &main, 65_000), Some((750, false)));
    let mut sidecar = samples[0].clone();
    sidecar.container.container_id = "sidecar".into();
    samples.push(sidecar.clone());
    assert_eq!(usage(&samples, &both, 65_000), None, "sidecar is stale");
    sidecar.ts_ms = 60_500;
    samples.push(sidecar.clone());
    assert_eq!(usage(&samples, &both, 65_000), Some((1500, false)));
    sidecar.ts_ms = 60_550;
    sidecar.final_sample = true;
    samples.push(sidecar);
    assert_eq!(
        usage(&samples, &both, 65_000),
        None,
        "inventory still says live"
    );
    assert_eq!(
        usage(&samples, &main, 65_000),
        Some((1500, true)),
        "exited sidecar only contributes its past peak"
    );
}

#[expect(dead_code, reason = "helper for remote borrower admission tests")]
fn remote_borrower_ledger(
    coordinator: &mut crate::Manager<crate::SqliteStore>,
) -> &mut wrq_core::Ledger {
    &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
}

#[test]
fn profile_pool_refresh_without_a_pool_is_safe() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    crate::admission_cpu::refresh_pool(&mut coordinator, 0);
}

#[test]
fn profile_feed_uses_stored_history_and_running_elapsed_time() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_profile=true\ncpu_history_attempts=1\ncpu_min_attempts=1\ncpu_profile_horizon='10s'\n").unwrap();
    coordinator.state.ledger.reload(config);
    coordinator.state.ledger.admit_next().unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        store
            .save_figures("old", 0, Some(&key), "passed", 1, &figures(1.0, 1.0, 1.0))
            .unwrap();
        store
            .store_profile("old", 0, &[Some(0.9), Some(0.1)])
            .unwrap();
    }
    refresh_running(&mut coordinator, 0);
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    refresh_running(&mut coordinator, 10_000);
    assert!(coordinator.state.ledger.admit_next().is_some());
}

#[test]
fn waiting_history_is_counted_and_switch_off_uses_declarations() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_history_attempts=2\ncpu_min_attempts=2\ncpu_percentile='median'\n").unwrap();
    coordinator.state.ledger.reload(config.clone());
    coordinator.state.ledger.admit_next().unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-3").unwrap(),
        3000,
    )
    .unwrap();
    refresh_running(&mut coordinator, 100_000);
    let mut no_history = coordinator.state.ledger.clone();
    assert!(no_history.admit_next().is_some());
    assert!(no_history.admit_next().is_none());
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..2 {
            store
                .save_figures(
                    &format!("waiting-old-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(0.6, 1.0, 1.0),
                )
                .unwrap();
        }
    }
    refresh_running(&mut coordinator, 100_000);
    // A running job on a burst counts at most its declaration in the waiting numbers.
    let running = coordinator.state.ledger.running()[0].id.clone();
    coordinator.state.ledger.observe_counted_cpu(&running, 2000);
    let id = coordinator.state.ledger.waiting_ids().remove(0);
    let numbers = coordinator.state.ledger.waiting_numbers(&id, &[]).unwrap();
    let reason = wrq_core::waiting_sentence(&numbers);
    assert!(
        reason.contains("needs 0.6 CPUs measured (1 declared); 1.0 free of 2 in pool"),
        "{reason}"
    );
    refresh_running(&mut coordinator, 100_000);
    let mut enabled = coordinator.state.ledger.clone();
    assert!(enabled.admit_next().is_some());
    assert!(
        enabled.admit_next().is_some(),
        "waiting jobs use their configured measured demand"
    );
    let mut off = config;
    off.admit_by_history.cpu = false;
    coordinator.state.ledger.reload(off);
    assert!(coordinator.state.ledger.admit_next().is_some());
    assert!(
        coordinator.state.ledger.admit_next().is_none(),
        "off uses declarations"
    );
}

// r[verify sched.history-key]
#[test]
fn waiting_history_is_isolated_by_project_and_name_and_excludes_ci() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_history_attempts=2\ncpu_min_attempts=2\n").unwrap();
    coordinator.state.ledger.reload(config);
    coordinator.state.ledger.admit_next().unwrap();
    for (id, project, name) in [
        ("match", "test", "gate"),
        ("project", "other", "gate"),
        ("name", "test", "other"),
        ("ci", "test", "gate"),
    ] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            2000,
        )
        .unwrap();
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.source.project = project.into();
        job.name = name.into();
    }
    let forgejo = HostConfig::parse("[cpus]\ngeneral=[0]\ntla=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\n").unwrap().only_forgejo().unwrap().clone();
    coordinator.state.jobs.get_mut("ci").unwrap().ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "o/r",
            crate::forgejo_job::CiProfile::DEFAULT,
            &forgejo,
        )
        .unwrap(),
    );
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..2 {
            store
                .save_figures(
                    &format!("isolated-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(0.2, 0.2, 0.2),
                )
                .unwrap();
        }
    }
    refresh_running(&mut coordinator, 100_000);
    for id in ["match", "project", "name", "ci"] {
        let mut ledger = coordinator.state.ledger.clone();
        for other in ["match", "project", "name", "ci"] {
            if other != id {
                assert!(ledger.withdraw(&JobId::new(other)));
            }
        }
        assert_eq!(ledger.admit_next().is_some(), id == "match", "{id}");
    }
}

#[test]
fn waiting_ci_history_uses_frozen_workflow_and_respects_switch() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\n").unwrap();
    coordinator.state.ledger.reload(config.clone());
    coordinator.state.ledger.admit_next().unwrap();
    let mut waiting = crate::fixtures::container_submission("job-2").unwrap();
    waiting.job_file = waiting.job_file.replace("cpus=1", "cpus=2");
    crate::fixtures::submit(&mut coordinator, waiting, 2000).unwrap();
    let forgejo = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\n").unwrap().only_forgejo().unwrap().clone();
    let job = coordinator.state.jobs.get_mut("job-2").unwrap();
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "o/r",
            crate::forgejo_job::CiProfile::DEFAULT,
            &forgejo,
        )
        .unwrap(),
    );
    job.forgejo = Some(crate::http_tests::forgejo_source());
    assert!(job.figures_key().is_none());
    job.forgejo.as_mut().unwrap().workflow_id = Some("checks.yml".into());
    let repo_id = job.forgejo.as_ref().unwrap().repo_id;
    job.forgejo.as_mut().unwrap().repo_id = 0;
    assert!(job.waiting_figures_key().is_none());
    job.forgejo.as_mut().unwrap().repo_id = repo_id;
    let key = FiguresKey::Ci {
        repo_id: job.forgejo.as_ref().unwrap().repo_id,
        workflow: "checks.yml".into(),
        job: job.name.clone(),
    };
    assert_eq!(job.waiting_figures_key(), Some(key.clone()));
    job.source.branch = Some("another-branch".into());
    assert_eq!(job.waiting_figures_key(), Some(key.clone()));
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..3 {
            store
                .save_figures(
                    &format!("waiting-ci-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(0.2, 0.2, 0.2),
                )
                .unwrap();
        }
    }
    refresh_running(&mut coordinator, 100_000);
    // Leave 1.5 CPUs free: only measured demand can fit the two-CPU waiting job.
    coordinator
        .state
        .ledger
        .observe_counted_cpu(&JobId::new("job-1"), 500);
    assert!(
        coordinator.state.ledger.clone().admit_next().is_some(),
        "keyed waiting CI uses history"
    );
    coordinator
        .state
        .jobs
        .get_mut("job-2")
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap()
        .workflow_id = None;
    refresh_running(&mut coordinator, 100_000);
    coordinator
        .state
        .ledger
        .observe_counted_cpu(&JobId::new("job-1"), 500);
    assert!(
        coordinator.state.ledger.clone().admit_next().is_none(),
        "unknown workflow uses declaration"
    );
    coordinator
        .state
        .jobs
        .get_mut("job-2")
        .unwrap()
        .forgejo
        .as_mut()
        .unwrap()
        .workflow_id = Some("checks.yml".into());
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-3").unwrap(),
        3000,
    )
    .unwrap();
    let ci = coordinator.state.jobs["job-2"].ci.clone();
    let source = coordinator.state.jobs["job-2"].forgejo.clone();
    let job = coordinator.state.jobs.get_mut("job-3").unwrap();
    job.ci = ci;
    job.forgejo = source;
    refresh_running(&mut coordinator, 100_000);
    let mut off = config;
    off.admit_by_history.cpu = false;
    coordinator.state.ledger.reload(off);
    refresh_running(&mut coordinator, 100_000);
    let mut ledger = coordinator.state.ledger.clone();
    assert!(ledger.admit_next().is_some());
    assert!(ledger.admit_next().is_none(), "off counts declared CPUs");
}

// r[verify sched.history-key]
#[test]
fn ci_history_counts_by_workflow_and_missing_identity_counts_declared() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\n").unwrap();
    coordinator.state.ledger.reload(config);
    coordinator.state.ledger.admit_next().unwrap();
    for (id, time) in [("job-2", 2000), ("job-3", 3000)] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            time,
        )
        .unwrap();
    }
    let forgejo = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\n").unwrap().only_forgejo().unwrap().clone();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "o/r",
            crate::forgejo_job::CiProfile::DEFAULT,
            &forgejo,
        )
        .unwrap(),
    );
    job.forgejo = Some(crate::http_tests::forgejo_source());
    job.ci.as_mut().unwrap().workflow_id = Some("checks.yml".into());
    let key = job.figures_key().unwrap();
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..3 {
            store
                .save_figures(
                    &format!("old-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(0.0, 0.0, 0.0),
                )
                .unwrap();
        }
    }
    refresh_running(&mut coordinator, 100_000);
    let mut keyed = coordinator.state.ledger.clone();
    assert!(keyed.admit_next().is_some());
    assert!(
        keyed.admit_next().is_some(),
        "keyed CI history makes room for both jobs"
    );
    coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .write(&Sample {
            container: ContainerId {
                container_id: "ci-task".into(),
                job_id: "job-1".into(),
            },
            ts_ms: 95_000,
            cpu_usage: 0.5,
            memory_usage: 0,
            job_name: None,
            source_project: None,
            kind: None,
            host: None,
            pool: None,
            service: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            host_cpu_pressure: Vec::new(),
            final_cpu_usec: None,
            final_sample: false,
            interval_ms: None,
            reading_count: None,
            cpu_max: None,
            memory_max: None,
            memory_peak: None,
        })
        .unwrap();
    refresh_running(&mut coordinator, 100_000);
    let mut burst = coordinator.state.ledger.clone();
    assert!(burst.admit_next().is_some());
    assert!(
        burst.admit_next().is_none(),
        "CI live use above its history counts too"
    );
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .ci
        .as_mut()
        .unwrap()
        .workflow_id = None;
    refresh_running(&mut coordinator, 100_000);
    let mut missing = coordinator.state.ledger.clone();
    assert!(missing.admit_next().is_some());
    assert!(
        missing.admit_next().is_none(),
        "missing workflow counts declared CPUs"
    );
}

#[test]
fn live_cpu_peak_over_declaration_leaves_room_for_another_eight_cpu_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let cpus = "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]";
    let config = HostConfig::parse(&format!("[cpus]\ntla=[]\ngeneral={cpus}\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_profile=true\n")).unwrap();
    coordinator.state.ledger.reload(config.clone());
    coordinator.state.ledger.withdraw(&JobId::new("job-1"));
    for (id, time) in [("running", 2000), ("waiting", 3000)] {
        let mut submission = crate::fixtures::container_submission(id).unwrap();
        submission.job_file = submission.job_file.replace("cpus=1", "cpus=8");
        crate::fixtures::submit(&mut coordinator, submission, time).unwrap();
    }
    assert_eq!(
        coordinator.state.ledger.admit_next().unwrap().id,
        JobId::new("running")
    );
    coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .write(&Sample {
            container: ContainerId {
                container_id: "main".into(),
                job_id: "running".into(),
            },
            ts_ms: 95_000,
            cpu_usage: 8.0,
            cpu_max: Some(8.3),
            memory_usage: 0,
            job_name: None,
            source_project: None,
            kind: None,
            host: None,
            pool: None,
            service: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            host_cpu_pressure: Vec::new(),
            final_cpu_usec: None,
            final_sample: false,
            interval_ms: None,
            reading_count: None,
            memory_max: None,
            memory_peak: None,
        })
        .unwrap();
    refresh_running(&mut coordinator, 100_000);
    let ledger = &mut coordinator.state.ledger;
    let running = JobId::new("running");
    // Replacing a raw observation with the expected value should leave the ledger unchanged.
    // This checks the coordinator's writes without going through the ledger's read-time caps.
    let mut expected = ledger.clone();
    expected.observe_counted_cpu(&running, 8000);
    assert!(
        *ledger == expected,
        "coordinator sent uncapped counted CPUs"
    );
    expected.observe_cpu_profile(&running, None, 0, 8000);
    assert!(
        *ledger == expected,
        "coordinator sent an uncapped profile live peak"
    );

    // Keep checking the single-figure admission result after inspecting both writes.
    let mut config = config;
    config.admit_by_history.cpu_profile = false;
    ledger.reload(config);
    let waiting = JobId::new("waiting");
    let counted = ledger
        .waiting_numbers(&waiting, &[])
        .unwrap()
        .counted_cpus
        .unwrap();
    assert_eq!(counted.held_milli_cpus, 8000);
    assert_eq!(ledger.admit_next().unwrap().id, waiting);
}

// r[verify sched.counted-cpu]
#[test]
fn local_running_history_and_recent_burst_control_admission() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_history_attempts=2\ncpu_min_attempts=2\ncpu_live_window='10s'\n").unwrap();
    coordinator.state.ledger.reload(config.clone());
    coordinator.state.ledger.admit_next().unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-3").unwrap(),
        3000,
    )
    .unwrap();
    refresh_running(&mut coordinator, 100_000);
    let mut before_history = coordinator.state.ledger.clone();
    assert!(before_history.admit_next().is_some());
    assert!(
        before_history.admit_next().is_none(),
        "no history counts as declared"
    );
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..3 {
            store
                .save_figures(
                    &format!("old-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(0.25, if n == 0 { 1.0 } else { 0.5 }, 0.8),
                )
                .unwrap();
        }
        let mut sample = Sample {
            container: ContainerId {
                container_id: "main".into(),
                job_id: "job-1".into(),
            },
            ts_ms: 80_000,
            cpu_usage: 0.2,
            memory_usage: 0,
            job_name: None,
            source_project: None,
            kind: None,
            host: None,
            pool: None,
            service: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            host_cpu_pressure: Vec::new(),
            final_cpu_usec: None,
            final_sample: false,
            interval_ms: None,
            reading_count: None,
            cpu_max: Some(0.75),
            memory_max: None,
            memory_peak: None,
        };
        store.write(&sample).unwrap();
        sample.ts_ms = 95_000;
        sample.cpu_max = None;
        store.write(&sample).unwrap();
    }
    refresh_running(&mut coordinator, 85_000);
    let counted = coordinator
        .state
        .ledger
        .waiting_numbers(&JobId::new("job-2"), &[])
        .unwrap()
        .counted_cpus
        .unwrap();
    assert_eq!(
        counted.held_milli_cpus, 750,
        "recent burst counts above history without rounding up to quota"
    );
    refresh_running(&mut coordinator, 100_000);
    assert_eq!(
        coordinator.state.ledger.admit_next().unwrap().id,
        JobId::new("job-2")
    );
    let mut off = config;
    off.admit_by_history.cpu = false;
    coordinator.state.ledger.reload(off);
    assert!(
        coordinator.state.ledger.admit_next().is_none(),
        "off counts declared CPUs"
    );
}
