use crate::admission_memory::{measured_memory, refresh_memory};
use crate::run_figures::{FiguresKey, RunFigures};
use crate::sample_store::{ContainerId, Sample, SampleStore};
use wrq_core::{HostConfig, JobId};

const MIB: u64 = 1024 * 1024;

fn figures(peak_mib: u64) -> RunFigures {
    RunFigures {
        cpu_mean: 0.0,
        cpu_median: 0.0,
        cpu_p90: 0.0,
        cpu_peak: 0.0,
        memory_peak: peak_mib * MIB,
        throttled_usec: 0,
        contended_share: None,
        frozen_usec: 0,
        memory_summed: true,
    }
}

// r[verify sched.memory-estimate]
#[test]
fn measured_memory_is_the_largest_peak_plus_a_tenth_within_the_quota() {
    let history = [figures(100), figures(50), figures(80)];
    assert_eq!(measured_memory(&history, 128, 3), 110);
    assert_eq!(measured_memory(&history[..2], 128, 3), 128, "too few runs");
    assert_eq!(
        measured_memory(&[figures(126), figures(126), figures(126)], 128, 3),
        128,
        "capped"
    );
    let mut small = figures(0);
    small.memory_peak = 1;
    assert_eq!(
        measured_memory(&[small.clone(), small.clone(), small], 128, 3),
        2,
        "rounds up"
    );
}

/// A host with 256 MiB usable, four pool CPUs, and `admit_by_history.memory` on; every job of the
/// fixtures declares 1 CPU and 128 MiB.
fn history_config(memory: bool) -> HostConfig {
    HostConfig::parse(&format!(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='1280MiB'\nreserve='1GiB'\n\
         \
         [admit_by_history]\nmemory={memory}\ncpu_history_attempts=2\ncpu_min_attempts=2\ncpu_live_window='10s'\n"
    ))
    .unwrap()
}

fn admitted(coordinator: &crate::Manager<crate::SqliteStore>) -> usize {
    let mut ledger = coordinator.state.ledger.clone();
    ledger.admit_all().len()
}

// r[verify sched.memory-estimate]
#[test]
fn measured_and_live_memory_control_admission_and_the_switch_turns_it_off() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.reload(history_config(true));
    coordinator.state.ledger.admit_next().unwrap();
    for (id, time) in [("job-2", 2000), ("job-3", 3000)] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            time,
        )
        .unwrap();
    }
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(admitted(&coordinator), 1, "no history counts the 128 MiB");
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..2 {
            store
                .save_figures(
                    &format!("old-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(20),
                )
                .unwrap();
        }
    }
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(admitted(&coordinator), 2, "22 + 22 + 22 + 106 MiB fit");
    // A recent reading of the running job above its history counts too.
    let sample = |memory_mib: u64| Sample {
        container: ContainerId {
            container_id: "gate".into(),
            job_id: "job-1".into(),
        },
        ts_ms: 95_000,
        cpu_usage: 0.0,
        memory_usage: memory_mib * MIB,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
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
        final_cpu_usec: None,
        final_sample: false,
        memory_peak: None,
    };
    coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .write(&sample(120))
        .unwrap();
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(admitted(&coordinator), 1, "120 + 22 + 22 + 106 MiB do not");
    coordinator.state.ledger.reload(history_config(false));
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(admitted(&coordinator), 1, "off counts declarations");
    assert!(coordinator.state.ledger.finish(&JobId::new("job-1")));
    assert_eq!(admitted(&coordinator), 2);
}

#[test]
fn a_multi_container_job_counts_every_container_in_its_history() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.reload(history_config(true));
    coordinator.state.ledger.admit_next().unwrap();
    for (id, time) in [("job-2", 2000), ("job-3", 3000)] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            time,
        )
        .unwrap();
    }
    // Each attempt had a main container and a sidecar resident at once, 40 MiB at their peaks.
    let reading = |container: &str| Sample {
        container: ContainerId {
            container_id: container.into(),
            job_id: "old".into(),
        },
        ts_ms: 1000,
        cpu_usage: 0.0,
        memory_usage: 30 * MIB,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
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
        final_cpu_usec: None,
        final_sample: false,
        memory_peak: Some(40 * MIB),
    };
    let both = crate::run_figures::figures(&[reading("main"), reading("sidecar")]).unwrap();
    assert_eq!(both.memory_peak, 80 * MIB);
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..2 {
            store
                .save_figures(&format!("old-{n}"), 0, Some(&key), "passed", n, &both)
                .unwrap();
        }
    }
    refresh_memory(&mut coordinator, 100_000);
    // Each job counts 88 MiB: 88 + 88 + the 40 MiB margin fit 256, a third at 88 more does not.
    // Counting one container (44 MiB) would have let all three in.
    assert_eq!(admitted(&coordinator), 1);
}

/// A figure as kept before a job's memory peak summed its containers: no `memory_summed` field.
fn kept_before_the_fix(peak_mib: u64) -> RunFigures {
    let mut json = serde_json::to_value(figures(peak_mib)).unwrap();
    json.as_object_mut().unwrap().remove("memory_summed");
    let old: RunFigures = serde_json::from_value(json).unwrap();
    assert!(!old.memory_summed);
    old
}

#[test]
fn figures_kept_before_the_memory_sum_count_the_quota_until_enough_new_ones_exist() {
    let old: Vec<_> = (0..10).map(|_| kept_before_the_fix(20)).collect();
    assert_eq!(measured_memory(&old, 128, 3), 128, "no trustworthy figure");
    let mut mixed = vec![figures(20), figures(20)];
    mixed.extend(old.clone());
    assert_eq!(measured_memory(&mixed, 128, 3), 128, "two are too few");
    mixed.push(figures(30));
    assert_eq!(
        measured_memory(&mixed, 128, 3),
        33,
        "the old ones are left out"
    );
    // CPU history keeps every figure.
    assert_eq!(
        crate::admission_cpu::measured_cpu(&old, wrq_core::CpuPercentile::P90, 4, 3),
        0
    );
}

#[test]
fn an_upgraded_store_admits_by_quota_until_new_figures_arrive() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.reload(history_config(true));
    coordinator.state.ledger.admit_next().unwrap();
    for (id, time) in [("job-2", 2000), ("job-3", 3000)] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            time,
        )
        .unwrap();
    }
    let key = FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..2 {
            store
                .save_figures(
                    &format!("old-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &kept_before_the_fix(20),
                )
                .unwrap();
        }
    }
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(
        admitted(&coordinator),
        1,
        "old figures count the 128 MiB quota"
    );
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 2..4 {
            store
                .save_figures(
                    &format!("new-{n}"),
                    0,
                    Some(&key),
                    "passed",
                    n,
                    &figures(20),
                )
                .unwrap();
        }
    }
    refresh_memory(&mut coordinator, 100_000);
    assert_eq!(
        admitted(&coordinator),
        2,
        "the two new ones are the last two attempts counted"
    );
}

#[test]
fn refresh_pool_memory_updates_waiting_and_running_pool_jobs() {
    use wrq_core::{Pool, PoolHost};
    let dir = tempfile::tempdir().unwrap();
    let cfg = HostConfig::parse(
        "[cpus]\ntla = [0, 1]\ngeneral = [2, 3]\n[memory]\ntotal = \"1GiB\"\nreserve = \"512MiB\"\n[admit_by_history]\nmemory = true\ncpu_min_attempts = 1\n",
    )
    .unwrap();
    let pool = Pool::new(
        vec![PoolHost {
            name: "a".into(),
            context: "a".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let job1 = crate::fixtures::container_submission("p-1").unwrap();
    coordinator.submit(&job1, 1_000).unwrap();
    let key = coordinator.state.jobs["p-1"].figures_key().unwrap();
    store
        .save_figures("hist-1", 0, Some(&key), "passed", 1, &figures(32))
        .unwrap();
    coordinator.samples = Some(std::sync::Mutex::new(store));
    // Waiting job gets its counted memory refreshed on the pool host.
    crate::admission_memory::refresh_pool_memory(&mut coordinator, 2_000);
    let placed = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(placed.admission.id, JobId::new("p-1"));
    // Submit a second waiting job and refresh both running and waiting pool jobs.
    let job2 = crate::fixtures::container_submission("p-2").unwrap();
    coordinator.submit(&job2, 2_000).unwrap();
    crate::admission_memory::refresh_pool_memory(&mut coordinator, 3_000);
}
