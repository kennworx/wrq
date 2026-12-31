// r[verify jobs.model-progress]
#[test]
fn supervisor_records_progress_while_checker_runs() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; sleep 0.2; echo 'Progress(3) at now: 30 states generated, 15 distinct states found, 7 states left on queue.'; echo '  accounted at search end  1.5 MiB'; sleep 0.2"]);
    crate::supervisor::supervise(&request(), root.path(), &mut command).unwrap();
    let _series = crate::series::Series::open(&root.path().join("state/series"), 1000).unwrap();
    let rows: Vec<_> = crate::series::read_facts(&root.path().join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (rows[1].from_depth, rows[1].to_depth, rows[1].size),
        (2, 3, 10)
    );
    assert!(rows[1].running_ms > rows[0].running_ms);
    assert_eq!(rows[2].resources.engine_accounted, Some(1_572_864));
    assert!(
        fs::metadata(root.path().join("state/series.facts.jsonl"))
            .unwrap()
            .len()
            > 0
    );
}

#[test]
fn tlc_levels_are_recorded_once_a_minute_and_flagged_coarse() {
    use std::process::Command;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut tlc = request();
    tlc.engine = Engine::Tlc;
    // TLC's minute lines carry a timestamp and rates, and one can span several levels.
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(2) at 2026-11-17 10:00:00: 1,234 states generated (5,678 s/min), 456 distinct states found (789 ds/min), 12 states left on queue.'; sleep 0.2; echo 'Progress(7) at 2026-11-17 10:01:00: 9,000 states generated (7,766 s/min), 3,000 distinct states found (2,544 ds/min), 40 states left on queue.'; sleep 0.2"]);
    crate::supervisor::supervise(&tlc, root.path(), &mut command).unwrap();
    let rows = series_rows(root.path());
    let levels: Vec<_> = rows.iter().filter(|row| row.kind == "level").collect();
    assert_eq!(levels.len(), 2);
    assert_eq!(
        (levels[1].from_depth, levels[1].to_depth, levels[1].size),
        (3, 7, 2544)
    );
    assert!(rows
        .iter()
        .all(|row| row.resolution_ms == 60_000 && row.coarse));
    // tlx without a profiling report still records fine progress and resources.
    let finer = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = finer.path().join("state/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("queue"), b"data").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'"]);
    crate::supervisor::supervise(&request(), finer.path(), &mut command).unwrap();
    let rows = series_rows(finer.path());
    let [level] = rows.as_slice() else {
        panic!("expected one level row, got {rows:?}");
    };
    assert_eq!(level.kind, "level");
    assert_eq!(level.resolution_ms, 10_000);
    assert!(!level.coarse);
    assert_eq!(level.counts.distinct, 5);
    assert_eq!(level.resources.disk_bytes, 4);
    assert_eq!(level.resources.engine_accounted, None);
}

fn series_rows(root: &Path) -> Vec<crate::LevelRecord> {
    crate::series::read_facts(&root.join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect()
}

#[test]
fn supervisor_records_heartbeat_during_a_long_level() {
    use std::process::Command;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    // A one-second heartbeat and a two-second level, not ten and eleven.
    crate::supervisor::SHORT_HEARTBEAT.set(Some(std::time::Duration::from_secs(1)));
    let mut request = request();
    request.cap_secs = 30;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; sleep 2"]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let rows: Vec<_> = crate::series::read_facts(&root.path().join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    assert!(rows
        .iter()
        .any(|row| row.kind == "heartbeat" && row.running_ms >= 1_000));
}

// r[verify jobs.resume-state]
#[test]
fn supervisor_resumes_the_prior_series() {
    use std::{fs, process::Command};
    let first = tempfile::tempdir_in("../../tmp").unwrap();
    let mut initial = request();
    initial.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; exec sleep 5"]);
    crate::supervisor::supervise(&initial, first.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(first.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    let mut failed_resume =
        crate::series::Series::open(&first.path().join("state/series"), 1000).unwrap();
    failed_resume
        .resume(
            std::time::Duration::from_millis(facts.elapsed_ms.saturating_add(1)),
            std::time::Duration::from_secs(10),
        )
        .unwrap();
    let prior_levels: Vec<_> =
        crate::series::read_facts(&first.path().join("state/series.facts.jsonl"))
            .unwrap()
            .into_iter()
            .map(|f| match f {
                crate::RunnerFact::Level { record, .. } => record,
            })
            .collect();
    // A resumed attempt starts in a fresh directory: the checkpoint carries no spool, and the
    // coordinator hands the earlier attempts' series back as `prior_levels`.
    let second = tempfile::tempdir_in("../../tmp").unwrap();
    let mut resumed = request();
    resumed.prior_levels = prior_levels.clone();
    resumed.prior_running_ms = facts.elapsed_ms.saturating_add(2);
    resumed.recovery = Some(crate::Recovery {
        cpus: 1,
        fingerprint: None,
    });
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.1; echo 'Progress(3) at now: 30 states generated, 15 distinct states found, 7 states left on queue.'; sleep 0.1"]);
    crate::supervisor::supervise(&resumed, second.path(), &mut command).unwrap();
    let facts = crate::series::read_facts(&second.path().join("state/series.facts.jsonl")).unwrap();
    let rows: Vec<_> = facts
        .iter()
        .map(|f| match f {
            crate::RunnerFact::Level { sequence, record } => (*sequence, record),
        })
        .collect();
    // This attempt reports only its own records, numbered from 1; the earlier attempts' stay with
    // the coordinator, so nothing is reported twice.
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].0, rows[0].1.kind.as_str()), (1, "resume"));
    assert_eq!(rows[0].1.counts.depth, 1);
    assert_eq!(rows[1].0, 2);
    assert_eq!(
        (rows[1].1.from_depth, rows[1].1.to_depth, rows[1].1.size),
        (2, 3, 10)
    );
    let before = prior_levels.last().unwrap().running_ms;
    assert!(rows[0].1.running_ms >= before);
    assert!(rows[1].1.running_ms > before);
}

#[test]
fn supervisor_refuses_an_unwritable_database_before_starting_the_checker() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("state/series.facts.jsonl")).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "touch checker-started"]);
    assert!(crate::supervisor::supervise(&request(), root.path(), &mut command).is_err());
    crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
    assert!(!root.path().join("checker-started").exists());
}

#[test]
fn supervisor_stops_the_checker_if_recording_fails() {
    use std::{process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    // The spool opens fine; the checker then makes it unwritable before its first progress line.
    command.args(["-c", "touch checker-ran; mkdir state/series.facts.jsonl; echo 'Progress(1) at now: 1 states generated, 1 distinct states found, 1 states left on queue.'; sleep 0.3; touch checker-continued"]);
    assert!(crate::supervisor::supervise(&request(), root.path(), &mut command).is_err());
    crate::clock::sleep_blocking(Duration::from_millis(400));
    assert!(root.path().join("checker-ran").exists());
    assert!(!root.path().join("checker-continued").exists());
}

// r[verify jobs.model-time-cap]
#[test]
fn tla_cap_waits_for_the_next_complete_checkpoint() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 1;
    request.prior_running_ms = 1000;
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.2; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; exec sleep 5"]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert!(facts.elapsed_ms >= 200);
}

#[test]
fn tla_supervisor_records_engine_facts_and_checkpoints() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Error: Invariant Safety is violated.'; echo '5 states generated, 3 distinct states found, 1 states left on queue.'; exit 12"]);
    supervise(&request(), root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert_eq!(facts.exit_status, Some(12));
    assert!(!facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert_eq!(facts.tla.counts.unwrap().distinct, 3);
    assert_eq!(
        crate::settle_tla(
            facts.exit_status,
            &wrq_core::Expectation::Fail("Safety".into()),
            &facts.tla
        ),
        crate::Outcome::Passed
    );
    fs::remove_dir_all(root.path().join("state")).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo OutOfMemoryError >&2; exit 255"]);
    supervise(&request(), root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.tla.out_of_memory);
    assert!(facts.tla.checkpoint.is_none());
}
