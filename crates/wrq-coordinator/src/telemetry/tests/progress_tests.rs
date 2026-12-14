//! What `status` and the waiting line say a job is doing.
use crate::{AttemptStatus, Coordinator, Progress, Request, SqliteStore};
use wrq_runner::{Counts, LevelRecord, LevelResources, Phase, ResourceUse};

pub(crate) fn coordinator(dir: &tempfile::TempDir) -> Coordinator<SqliteStore> {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1,2]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='abc'").unwrap();
    Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap()
}

fn submit(coordinator: &mut Coordinator<SqliteStore>, id: &str, cpus: u32) {
    let mut submission = crate::coordinator_tests::submission();
    submission.id = id.into();
    submission.job_file = submission
        .job_file
        .replace("cpus=1", &format!("cpus={cpus}"));
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
}

pub(crate) fn call(
    coordinator: &mut Coordinator<SqliteStore>,
    verb: &str,
    id: Option<&str>,
) -> crate::Response {
    let mut request = Request::new(verb);
    request.id = id.map(str::to_owned);
    coordinator.handle(&request, 90_000).unwrap()
}

#[test]
fn a_queued_job_shows_its_position_and_what_it_waits_for() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    submit(&mut coordinator, "holder", 2);
    submit(&mut coordinator, "waiting", 2);
    // The holder takes both general CPUs, so the second job waits for CPUs.
    let admitted = coordinator.state.ledger.admit_all();
    assert_eq!(admitted.len(), 1);

    let reason = "the tests pool (2 of 2 CPUs admitted)";
    let wait = call(&mut coordinator, "wait", Some("waiting"));
    assert_eq!(
        wait.progress,
        format!("queued, position 1; waiting for {reason}")
    );
    let status = call(&mut coordinator, "status", None);
    let waiting = status.jobs.iter().find(|job| job.id == "waiting").unwrap();
    let progress = waiting.progress.as_ref().unwrap();
    assert_eq!(progress.position, Some(1));
    assert_eq!(progress.waiting_for.as_deref(), Some(reason));
    assert_eq!(progress.tla, None);
    // `ls` is the plain list: no standing is worked out for it.
    let ls = call(&mut coordinator, "ls", None);
    assert!(ls.jobs.iter().all(|job| job.progress.is_none()));
}

#[test]
fn status_describes_a_model_waiting_for_a_container_borrower_once() {
    use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Size};
    let config = HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\nmay_borrow=false\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=1\n").unwrap();
    let mut ledger = Ledger::new(config);
    let container = |name: &str| JobRequest {
        id: JobId::new(name),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(1),
        memory_mib: Some(1024),
        size: None,
    };
    ledger.submit(container("general")).unwrap();
    ledger.admit_next().unwrap();
    ledger.submit(container("loan")).unwrap();
    ledger.admit_next().unwrap();
    let id = JobId::new("model");
    ledger
        .submit(JobRequest {
            id: id.clone(),
            kind: JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(Size::Small),
        })
        .unwrap();
    let progress = Progress {
        position: Some(1),
        waiting_for: ledger.waiting_reason(&id),
        ..Progress::default()
    };
    assert_eq!(
        progress.describe().as_deref(),
        Some("position 1, waiting for TLA CPUs, held by a container job (loan)")
    );
}

/// Twelve levels of a search whose queue shrinks by 50k states a level while 1M are found: tlx
/// ten second resolution, a level every 20 s.
pub(crate) fn shrinking_series() -> Vec<LevelRecord> {
    (1..=12)
        .map(|depth| {
            let distinct = 1_000_000 * depth + 400_000;
            LevelRecord {
                kind: "level".into(),
                from_depth: depth,
                to_depth: depth,
                size: 1_000_000,
                counts: Counts {
                    depth,
                    generated: distinct * 4,
                    distinct,
                    queue: 1_000_000 - 50_000 * depth,
                },
                level_baseline: Counts::default(),
                counts_known: true,
                running_ms: depth * 20_000,
                resolution_ms: 10_000,
                coarse: false,
                merged: false,
                resumes: 0,
                wall_ms: 0,
                resources: LevelResources::default(),
            }
        })
        .collect()
}

pub(crate) fn running_tla(coordinator: &mut Coordinator<SqliteStore>) {
    let mut request = Request::new("submit");
    request.submission = Some(crate::coordinator_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Running;
    job.attempt = Some(AttemptStatus {
        timeout_ms: None,
        level_series: shrinking_series(),
        cpu_history: crate::model::CpuHistory::default(),
        level_sequence: 12,
        facts: None,
        host: "local".into(),
        started_ms: 0,
        ended_ms: None,
        memory_limit: 1 << 29,
        usage: ResourceUse::default(),
        last_output_ms: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        oom_reason: None,
        scratch_dir: None,
        log_lines: None,
    });
}

#[test]
fn a_running_tla_job_carries_its_counters_and_estimate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    running_tla(&mut coordinator);
    let id = coordinator.state.jobs.keys().next().unwrap().clone();

    let status = call(&mut coordinator, "status", None);
    let tla = status.jobs[0].progress.as_ref().unwrap().tla.unwrap();
    assert_eq!(
        (tla.depth, tla.distinct, tla.queue),
        (12, 12_400_000, 400_000)
    );
    // The single-run estimate stays in the numbers; the text gives the estimate from earlier runs.
    assert_eq!(tla.render(), "12.4M distinct states, eta 3m");

    let wait = call(&mut coordinator, "wait", Some(&id));
    assert_eq!(
        wait.progress,
        "running, elapsed 90s; 12.4M distinct states, no estimate: no comparable complete run to estimate from"
    );
}

#[test]
fn status_shows_the_disk_the_history_uses_to_a_tla_job_only() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    running_tla(&mut coordinator);
    submit(&mut coordinator, "plain", 1);
    let mut entry = crate::store_tests::run("r", "Spec.cfg", 100);
    entry.running_ms = 5;
    crate::Store::record_run(
        &mut coordinator.store,
        &entry,
        &[crate::store_tests::level(1)],
    )
    .unwrap();
    let disk = coordinator.history_disk().unwrap();

    let status = call(&mut coordinator, "status", None);
    let tla = status.jobs.iter().find(|job| job.tla.is_some()).unwrap();
    let plain = status.jobs.iter().find(|job| job.id == "plain").unwrap();
    assert_eq!(tla.progress.as_ref().unwrap().history, Some(disk));
    assert_eq!(plain.progress.as_ref().unwrap().history, None);
    assert_eq!((disk.runs, disk.series), (1, 1));
    assert_eq!(disk.cap_bytes, 1 << 30, "the default cap");
    assert!(disk.used_bytes > 0);
    let json = serde_json::to_value(tla).unwrap();
    assert_eq!(json["progress"]["history"]["cap_bytes"], 1u64 << 30);
}

#[test]
fn every_standing_has_its_text() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    submit(&mut coordinator, "job", 1);
    let mut job = coordinator.state.jobs["job"].clone();
    for (phase, line) in [
        (Phase::Stopping, "stopping"),
        (Phase::Paused, "paused"),
        (Phase::Ended, "ended"),
        (Phase::Running, "running, elapsed 0s"),
    ] {
        job.phase = phase;
        assert_eq!(Progress::default().line(&job, 0), line);
    }
    // A queued job nothing blocks yet has a place but no obstacle.
    let standing = Progress {
        position: Some(3),
        ..Progress::default()
    };
    assert_eq!(standing.describe().as_deref(), Some("position 3"));
    job.phase = Phase::Queued;
    assert_eq!(standing.line(&job, 0), "queued, position 3");
    assert_eq!(Progress::default().describe(), None);
}

#[test]
fn a_pool_names_the_obstacle_on_each_host() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
    let mut coordinator = Coordinator::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut submission = crate::coordinator_tests::submission();
    submission.job_file.push_str("\nplatforms=['linux/amd64']");
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let id = wrq_core::JobId::new("job-1");
    // Host 0 stops answering and host 1 has the wrong platform: each has its own reason.
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .available = false;
    assert_eq!(
        coordinator.state.waiting_for(&id).as_deref(),
        Some("runner unavailable on 0; platform linux/arm64 not supported on 1")
    );
}

/// A coordinator whose host config says `container` (a `[container]` table or nothing), with 64 GiB.
fn capped_coordinator(dir: &tempfile::TempDir, container: &str) -> Coordinator<SqliteStore> {
    let config = wrq_core::HostConfig::parse(&format!("[cpus]\ntla=[0]\ngeneral=[1,2]\n[memory]\ntotal='65GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='abc'\n{container}")).unwrap();
    Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap()
}

const CAP_8: &str = "[container]\nmemory_cap='8GiB'\n";

fn submit_declaring(coordinator: &mut Coordinator<SqliteStore>, id: &str, memory: &str) {
    let mut submission = crate::coordinator_tests::submission();
    submission.id = id.into();
    submission.job_file = submission.job_file.replace("128MiB", memory);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
}

fn cap_of(coordinator: &mut Coordinator<SqliteStore>, id: &str) -> Option<wrq_core::MemoryCap> {
    let status = call(coordinator, "status", None);
    let job = status.jobs.into_iter().find(|job| job.id == id);
    job.and_then(|job| job.progress)
        .and_then(|progress| progress.memory_cap)
}

#[test]
fn status_says_in_words_that_a_job_was_capped() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = capped_coordinator(&dir, CAP_8);
    submit_declaring(&mut coordinator, "cover", "22GiB");
    submit_declaring(&mut coordinator, "test", "4GiB");

    assert_eq!(
        cap_of(&mut coordinator, "cover"),
        Some(wrq_core::MemoryCap {
            declared_mib: 22 * 1024,
            cap_mib: 8 * 1024,
            exclusive_cpu: Some(false),
            pool_alternative_mib: None,
        })
    );
    assert_eq!(cap_of(&mut coordinator, "test"), None);
    let status = call(&mut coordinator, "status", None);
    let cover = status.jobs.iter().find(|job| job.id == "cover").unwrap();
    assert_eq!(
        cover.progress.as_ref().unwrap().describe().unwrap(),
        "position 1, waiting for admission; declared 22 GiB, capped to 8 GiB (container cap)"
    );
}

#[test]
fn a_host_without_the_key_does_not_cap() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = capped_coordinator(&dir, "");
    submit_declaring(&mut coordinator, "cover", "22GiB");
    assert_eq!(cap_of(&mut coordinator, "cover"), None);
}

#[test]
fn a_started_job_keeps_the_limit_it_started_with_when_the_cap_is_reloaded() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[1,2]\n[memory]\ntotal='65GiB'\nreserve='1GiB'\n[container]\nmemory_cap='64GiB'").unwrap();
    let mut coordinator = capped_coordinator(&dir, CAP_8);
    coordinator.state.ledger.reload(config);
    submit_declaring(&mut coordinator, "cover", "96GiB");
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs.get_mut("cover").unwrap();
    job.record_admission(&admission, None, None);
    job.phase = Phase::Ended;
    job.attempt = Some(AttemptStatus {
        timeout_ms: None,
        level_series: vec![],
        cpu_history: crate::model::CpuHistory::default(),
        level_sequence: 0,
        facts: None,
        host: "local".into(),
        started_ms: 0,
        ended_ms: Some(1),
        memory_limit: 64 << 30,
        usage: ResourceUse::default(),
        last_output_ms: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        oom_reason: None,
        scratch_dir: None,
        log_lines: None,
    });
    coordinator.state.ledger.reload(
        wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1,2]\n[memory]\ntotal='65GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
    );
    let cap = cap_of(&mut coordinator, "cover").unwrap();
    assert_eq!(
        cap.oom_reason(),
        "killed at its memory limit; capped from 96 GiB by the host's container cap of 64 GiB"
    );
}

#[test]
fn a_tla_job_is_not_capped() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = capped_coordinator(&dir, "[container]\nmemory_cap='64MiB'\n");
    let mut request = Request::new("submit");
    request.submission = Some(crate::coordinator_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    assert_eq!(cap_of(&mut coordinator, &id), None);
}

#[test]
fn status_shows_a_running_model_checks_workers_of_its_cpus() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    running_tla(&mut coordinator);
    let id = coordinator.state.jobs.keys().next().unwrap().clone();
    let admission = coordinator.state.ledger.admit_all().remove(0);
    coordinator
        .state
        .jobs
        .get_mut(&id)
        .unwrap()
        .record_admission(&admission, Some(30), None);
    let status = call(&mut coordinator, "status", None);
    let text = status.jobs[0]
        .progress
        .as_ref()
        .unwrap()
        .describe()
        .unwrap();
    assert_eq!(
        text,
        "12.4M distinct states, no estimate: no comparable complete run to estimate from; workers 1 of 1 CPUs"
    );
    // A TLC run resumed from a 4-thread checkpoint runs 4 workers on the 1 CPU it holds.
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']".into();
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 4,
            fingerprint: Some(55),
        },
    });
    let status = call(&mut coordinator, "status", None);
    let progress = status.jobs[0].progress.clone().unwrap();
    assert_eq!(
        progress.workers,
        Some(crate::Workers {
            workers: 4,
            cpus: 1
        })
    );
    assert_eq!(
        progress.describe().as_deref(),
        Some("12.4M distinct states, no estimate: no comparable complete run to estimate from; workers 4 of 1 CPUs")
    );
    // Before its first level a running check has its workers alone to show.
    let started = Progress {
        workers: progress.workers,
        ..Progress::default()
    };
    assert_eq!(started.describe().as_deref(), Some("workers 4 of 1 CPUs"));
}

#[test]
fn status_shows_a_running_model_checks_disk_against_the_cap_of_its_size() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    running_tla(&mut coordinator);
    let id = coordinator.state.jobs.keys().next().unwrap().clone();
    let admission = coordinator.state.ledger.admit_all().remove(0);
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    // No cap, no disk figure.
    job.record_admission(&admission, Some(30), None);
    let status = call(&mut coordinator, "status", None);
    assert_eq!(status.jobs[0].progress.as_ref().unwrap().disk, None);
    // 12.34 GiB measured against a 60 GiB cap.
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.record_admission(&admission, Some(30), Some(60 * 1024));
    job.attempt
        .as_mut()
        .unwrap()
        .level_series
        .last_mut()
        .unwrap()
        .resources
        .disk_bytes = (1_u64 << 30) * 1234 / 100;
    let status = call(&mut coordinator, "status", None);
    let progress = status.jobs[0].progress.clone().unwrap();
    assert_eq!(progress.disk.unwrap().cap_bytes, 60 << 30);
    assert_eq!(
        progress.describe().as_deref(),
        Some(
            "12.4M distinct states, no estimate: no comparable complete run to estimate from; disk 12.3 of 60.0 GiB; workers 1 of 1 CPUs"
        )
    );
    // `wrq status --json` carries both numbers.
    let json = serde_json::to_value(&status.jobs[0]).unwrap();
    assert_eq!(json["admitted"]["disk_cap_mib"], 60 * 1024);
    assert_eq!(json["progress"]["disk"]["cap_bytes"], 60_u64 << 30);
}
