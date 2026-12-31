//! The supervisor stops the engine at the disk cap of its size. The fake engines write
//! sparse files, which the walk counts by length, so a test "writes" gigabytes without the disk.
use crate::supervisor::{supervise, ExecFacts, ExecRequest};
use crate::{Outcome, PauseKind};
use std::{fs, path::Path, process::Command, time::Duration};
use wrq_core::Engine;

const GIB: u64 = 1024 * 1024 * 1024;

fn request(cap_gib: u64) -> ExecRequest {
    ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 128,
        // A time cap far away: only the disk cap can stop these runs.
        cap_secs: 3600,
        disk_cap_bytes: Some(cap_gib * GIB),
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    }
}

/// Run `script` as the engine under a 100 ms heartbeat and read the facts it leaves.
fn run(request: &ExecRequest, root: &Path, script: &str) -> ExecFacts {
    crate::supervisor::SHORT_HEARTBEAT.set(Some(Duration::from_millis(100)));
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    supervise(request, root, &mut command).unwrap();
    serde_json::from_slice(&fs::read(root.join("state/facts.json")).unwrap()).unwrap()
}

/// A complete checkpoint, as the engine's log and files show it.
const CHECKPOINT: &str =
    "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; \
                          echo 'Checkpointing completed.'";

#[test]
fn a_final_stable_copy_runs_after_an_older_copy_finishes() {
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    crate::supervisor_snapshot::COPY_DELAY_MS.store(500, Ordering::Relaxed);
    let facts = run(&request(5), root.path(),
        "mkdir -p state/scratch/checkpoint; echo first > state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; sleep 0.2; rm -rf state/scratch/checkpoint; mkdir -p state/scratch/checkpoint; echo second > state/scratch/checkpoint/MANIFEST; exit 0");
    crate::supervisor_snapshot::COPY_DELAY_MS.store(0, Ordering::Relaxed);
    let checkpoint = facts.tla.checkpoint.unwrap();
    assert_eq!(
        fs::read_to_string(
            root.path()
                .join("state")
                .join(checkpoint)
                .join("checkpoint/MANIFEST")
        )
        .unwrap()
        .trim(),
        "second"
    );
}

#[test]
fn a_stalled_copy_is_stopped_at_the_deadline_and_the_job_settles() {
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    crate::supervisor_snapshot::COPY_DELAY_MS.store(3000, Ordering::Relaxed);
    crate::supervisor_snapshot::COPY_TIMEOUT_MS.store(100, Ordering::Relaxed);
    let start = std::time::Instant::now();
    let facts = run(
        &request(1),
        root.path(),
        &format!("{CHECKPOINT}; sleep 0.2; truncate -s 2G state/scratch/data; exec sleep 30"),
    );
    assert!(facts.cap_exhausted);
    assert!(start.elapsed() < Duration::from_secs(2));
}

// r[verify jobs.model-disk-cap]
#[test]
fn a_stalled_checkpoint_copy_does_not_delay_the_disk_cap() {
    use std::sync::atomic::Ordering;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    crate::supervisor_snapshot::COPY_DELAY_MS.store(2000, Ordering::Relaxed);
    let facts = run(
        &request(1),
        root.path(),
        &format!("{CHECKPOINT}; sleep 0.2; truncate -s 2G state/scratch/data; sleep 1; touch state/too_late; exec sleep 30"),
    );
    crate::supervisor_snapshot::COPY_DELAY_MS.store(0, Ordering::Relaxed);
    assert!(facts.cap_exhausted, "{facts:?}");
    assert!(!root.path().join("state/too_late").exists());
}

// r[verify jobs.model-disk-cap]
#[test]
fn an_engine_below_the_cap_is_left_alone() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = run(
        &request(2),
        root.path(),
        "truncate -s 1G state/scratch/data; sleep 0.5; exit 0",
    );
    assert!(!facts.cap_exhausted, "{facts:?}");
    assert_eq!(facts.exit_status, Some(0));
    assert_eq!(facts.pause_kind, None);
}

#[test]
fn an_engine_without_a_cap_is_never_stopped_for_disk() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut uncapped = request(1);
    uncapped.disk_cap_bytes = None;
    let facts = run(
        &uncapped,
        root.path(),
        "truncate -s 5G state/scratch/data; sleep 0.5; exit 0",
    );
    assert!(!facts.cap_exhausted, "{facts:?}");
    assert_eq!(facts.exit_status, Some(0));
}

// r[verify jobs.model-disk-cap]
#[test]
fn an_engine_at_the_cap_with_a_checkpoint_pauses_naming_the_cap_and_the_size() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = run(
        &request(1),
        root.path(),
        &format!("{CHECKPOINT}; sleep 0.3; mkdir -p state/recover; truncate -s 2G state/recover/data; exec sleep 30"),
    );
    assert!(facts.cap_exhausted, "{facts:?}");
    assert_eq!(facts.signal, Some(9));
    assert!(facts.tla.checkpoint.is_some(), "{facts:?}");
    // Stopped by the heartbeat, not by the one-hour time cap.
    assert!(facts.elapsed_ms < 10_000, "{facts:?}");
    assert_eq!(facts.pause_kind, Some(PauseKind::Cap));
    let reason = facts.cap_reason.as_deref().unwrap();
    assert!(
        reason.starts_with("at its disk cap of 1.0 GiB (2.0 GiB reached); checkpoint "),
        "{reason}"
    );
    let pause = crate::lifecycle::cap_stop(&facts, Duration::from_hours(1));
    assert_eq!(pause.kind, PauseKind::Cap);
    assert_eq!(pause.text, reason);
    let outcome = crate::lifecycle::with_checkpoint(Outcome::Paused(pause.clone()), true);
    assert_eq!(outcome, Outcome::Paused(pause));
}

// r[verify jobs.model-disk-cap]
#[test]
fn the_emitted_model_counts_towards_the_cap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = run(
        &request(1),
        root.path(),
        &format!("{CHECKPOINT}; mkdir -p state/emit; truncate -s 600M state/emit/a; truncate -s 600M state/scratch/b; exec sleep 30"),
    );
    assert!(facts.cap_exhausted, "{facts:?}");
    assert!(facts.cap_reason.unwrap().contains("(1.1 GiB reached)"));
}

// r[verify jobs.model-no-checkpoint]
#[test]
fn an_engine_at_the_cap_without_a_checkpoint_ends_with_an_error_naming_the_cap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = run(
        &request(1),
        root.path(),
        "truncate -s 3G state/scratch/data; exec sleep 30",
    );
    assert!(facts.cap_exhausted, "{facts:?}");
    assert_eq!(facts.tla.checkpoint, None);
    let paused = crate::lifecycle::cap_stop(&facts, Duration::from_hours(1));
    let Outcome::Error(error) = crate::lifecycle::with_checkpoint(Outcome::Paused(paused), false)
    else {
        panic!("a disk cap without a checkpoint is an error")
    };
    assert_eq!(
        error,
        "at its disk cap of 1.0 GiB (3.0 GiB reached); no complete checkpoint was retained"
    );
}

// r[verify jobs.model-no-checkpoint]
#[test]
fn a_time_cap_pause_without_a_checkpoint_keeps_its_old_error() {
    let pause = crate::Pause::new(PauseKind::Cap, "at its 300s cap; no checkpoint");
    assert_eq!(
        crate::lifecycle::with_checkpoint(Outcome::Paused(pause), false),
        Outcome::Error("cap reached but no complete checkpoint was retained".into())
    );
}

// r[verify jobs.resume-state]
#[test]
fn a_resume_at_a_bigger_cap_continues_from_the_data_it_kept() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let first = run(
        &request(1),
        root.path(),
        &format!("{CHECKPOINT}; truncate -s 2G state/scratch/data; exec sleep 30"),
    );
    assert!(first.cap_exhausted, "{first:?}");
    let mut bigger = request(4);
    bigger.recovery = Some(crate::supervisor::Recovery {
        cpus: 1,
        fingerprint: None,
    });
    // The kept 2 GiB are under the new cap: the engine finishes.
    let second = run(
        &bigger,
        root.path(),
        "test -f state/scratch/data && sleep 0.5 && exit 0",
    );
    assert!(!second.cap_exhausted, "{second:?}");
    assert_eq!(second.exit_status, Some(0));
}

#[test]
fn the_walk_counts_scratch_recover_and_emit_by_length_within_a_time_limit() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    for (dir, bytes) in [
        ("scratch", 10),
        ("recover", 20),
        ("emit", 40),
        ("series", 80),
    ] {
        fs::create_dir_all(state.join(dir).join("deep")).unwrap();
        fs::write(state.join(dir).join("deep/data"), vec![0; bytes]).unwrap();
    }
    let sample = crate::series::resources_within(
        root.path(),
        &state,
        &state.join("scratch"),
        0,
        Duration::from_secs(60),
    );
    assert_eq!(sample.disk_bytes, 70);
    assert!(!sample.disk_incomplete);
    // More entries than the old bound of 10,000 are measured whole.
    for index in 0..10_001 {
        fs::write(state.join("scratch").join(index.to_string()), "x").unwrap();
    }
    let sample = crate::series::resources_within(
        root.path(),
        &state,
        &state.join("scratch"),
        0,
        Duration::from_secs(60),
    );
    assert_eq!(sample.disk_bytes, 70 + 10_001);
    assert!(!sample.disk_incomplete);
    // A walk past its time limit is reported incomplete, with what it summed.
    let sample = crate::series::resources_within(
        root.path(),
        &state,
        &state.join("scratch"),
        0,
        Duration::ZERO,
    );
    assert!(sample.disk_incomplete);
    assert!(sample.disk_bytes < 70 + 10_001);
}

#[test]
fn disk_walk_counts_scratch_on_an_external_path() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let external = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("recover")).unwrap();
    fs::write(state.join("recover/data"), vec![0; 20]).unwrap();
    fs::write(external.path().join("data"), vec![0; 100]).unwrap();
    let sample = crate::series::resources_within(
        root.path(),
        &state,
        external.path(),
        0,
        Duration::from_secs(60),
    );
    assert_eq!((sample.disk_bytes, sample.disk_incomplete), (120, false));
}

#[test]
fn the_disk_cap_of_the_size_reaches_the_engine_request() {
    let file =
        wrq_core::JobFile::parse("[jobs.t]\nkind='tla'\nspec='Tiny'\ncfgs=['Tiny.cfg']").unwrap();
    let job = file.tla("t").unwrap().unwrap();
    let admission = wrq_core::Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: wrq_core::JobId::new("t"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 512,
        tests_pool: None,
    };
    let input = wrq_core::TlaInput {
        configuration: "Tiny.cfg".into(),
        size: None,
        identity: "tlx abc".into(),
    };
    let mut size = wrq_core::SizeSpec {
        cpus: 1,
        memory_mib: 512,
        time_cap_secs: 30,
        may_borrow: false,
        disk_cap_mib: Some(20 * 1024),
    };
    let capped = crate::expand_tla("t", job, &input, &admission, &size).unwrap();
    assert_eq!(capped.exec.disk_cap_bytes, Some(20 * GIB));
    size.disk_cap_mib = None;
    let free = crate::expand_tla("t", job, &input, &admission, &size).unwrap();
    assert_eq!(free.exec.disk_cap_bytes, None);
    // A request written before the cap existed has none.
    let mut old = serde_json::to_value(&free.exec).unwrap();
    old.as_object_mut().unwrap().remove("disk_cap_bytes");
    assert_eq!(
        serde_json::from_value::<ExecRequest>(old)
            .unwrap()
            .disk_cap_bytes,
        None
    );
}

// r[verify jobs.quint-prepare]
#[test]
fn quint_preparation_stops_at_the_cap_with_an_error() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let job = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(job.join("model")).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(engines.join("quint.rev"), "revision").unwrap();
    fs::write(engines.join("apalache.version"), "version").unwrap();
    fs::write(
        engines.join("quint"),
        "#!/bin/sh\nmkdir -p state/emit\ntruncate -s 3G state/emit/big\nexec sleep 30\n",
    )
    .unwrap();
    fs::set_permissions(engines.join("quint"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = request(1);
    request.identity = "tlx abc; quint revision; apalache version".into();
    request.quint = Some(crate::QuintPrepare {
        model: "holder.qnt".into(),
        module: "holder".into(),
        init: "init".into(),
        step: "step".into(),
        invariants: vec![],
        temporal: None,
        constraint: None,
    });
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    crate::supervisor::SHORT_HEARTBEAT.set(Some(Duration::from_millis(100)));
    let error = crate::exec(&job, &engines).unwrap_err().to_string();
    assert_eq!(
        error,
        "Quint preparation stopped at its disk cap of 1.0 GiB (3.0 GiB reached)"
    );
}

#[test]
fn a_disk_cap_stop_is_a_cap_pause_even_when_a_pause_was_requested_before_it() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    // The pause request waits for a checkpoint that never comes; the disk cap is reached first.
    let facts = run(
        &request(1),
        root.path(),
        "touch state/pause.request; truncate -s 2G state/scratch/data; exec sleep 30",
    );
    assert!(facts.cap_exhausted, "{facts:?}");
    assert_eq!(facts.pause_kind, Some(PauseKind::Cap));
    assert!(facts
        .cap_reason
        .unwrap()
        .starts_with("at its disk cap of 1.0 GiB"));
}

/// The clock is asked before each path and before each entry of a directory: a directory of many
/// entries is cut in the middle of its listing, and none of the entries queued so far is read.
#[test]
fn the_time_limit_cuts_a_directory_in_the_middle_of_its_listing() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch")).unwrap();
    for index in 0..1000 {
        fs::write(state.join("scratch").join(index.to_string()), "x").unwrap();
    }
    // Calls 1 to 3 pop emit, recover (both missing) and scratch; calls 4 and 5 queue two entries;
    // the clock runs out at the third entry.
    let mut calls = 0;
    let (bytes, incomplete) = crate::series::walk_disk(&state, &state.join("scratch"), &mut || {
        calls += 1;
        calls > 5
    });
    assert!(incomplete);
    assert_eq!(bytes, 0, "no queued entry was read after the cut");
    assert_eq!(calls, 7, "the listing stopped at its cut: {calls} calls");
    // A clock that never runs out reads all of it.
    let (bytes, incomplete) =
        crate::series::walk_disk(&state, &state.join("scratch"), &mut || false);
    assert_eq!((bytes, incomplete), (1000, false));
}
