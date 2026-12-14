//! A Quint job is a TLA job: through `expand_*` and `exec` with the same fake engine, both kinds
//! leave the same records. A field one kind records and the other does not fails these tests.
use crate::{Counts, ExecFacts, ExecRequest, LevelRecord, Recovery, RunnerFact};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};

const QUINT_REV: &str = "8f5ca049111972f3cb64e7b4e5c18e71275b4dd3";
const LEVELS: &str = "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'\nsleep 0.2\necho 'Progress(3) at now: 30 states generated, 15 distinct states found, 7 states left on queue.'\necho '  accounted at search end  1.5 MiB'\nsleep 0.2";
const CHECKPOINTS: &str = "mkdir -p state/scratch/checkpoint\ntouch state/scratch/checkpoint/MANIFEST\necho 'Checkpointing completed.'\nexec sleep 5";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Tla,
    Quint,
}

/// What a record says apart from the clock and the disk: the shape both kinds must share.
type Shape = (String, u64, u64, u64, Counts, bool, u64, bool, u64);

fn shape(row: &LevelRecord) -> Shape {
    (
        row.kind.clone(),
        row.from_depth,
        row.to_depth,
        row.size,
        row.counts,
        row.counts_known,
        row.resolution_ms,
        row.coarse,
        row.resumes,
    )
}

fn shapes(rows: &[LevelRecord]) -> Vec<Shape> {
    rows.iter().map(shape).collect()
}

/// The request `expand_tla` or `expand_quint` gives an admitted job with the given cap.
fn request(kind: Kind, cap_secs: u64) -> ExecRequest {
    let admission = Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: JobId::new("m"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 512,
        tests_pool: None,
    };
    let size = SizeSpec {
        cpus: 1,
        memory_mib: 512,
        time_cap_secs: cap_secs,
        may_borrow: false,
        disk_cap_mib: None,
    };
    let input = |configuration: &str, identity: String| TlaInput {
        configuration: configuration.into(),
        size: None,
        identity,
    };
    match kind {
        Kind::Tla => {
            let file =
                JobFile::parse("[jobs.m]\nkind='tla'\nspec='Holder'\ncfgs=['Holder.cfg']").unwrap();
            crate::expand_tla(
                "m",
                file.tla("m").unwrap().unwrap(),
                &input("Holder.cfg", "tlx abc".into()),
                &admission,
                &size,
            )
        }
        Kind::Quint => {
            let file = JobFile::parse("[jobs.m]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
            crate::expand_quint(
                "m",
                file.quint("m").unwrap().unwrap(),
                &input(
                    "holder.qnt",
                    format!("tlx abc; quint {QUINT_REV}; apalache 0.62.4"),
                ),
                &admission,
                &size,
            )
        }
    }
    .unwrap()
    .exec
}

/// A host's engines directory whose `tlx` runs `tlx_body` and whose `quint` emits the model after
/// `quint_body`.
fn engines(root: &Path, tlx_body: &str, quint_body: &str) -> PathBuf {
    let dir = root.join("engines");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("tlx.rev"), "abc").unwrap();
    fs::write(dir.join("quint.rev"), QUINT_REV).unwrap();
    fs::write(dir.join("apalache.version"), "0.62.4").unwrap();
    fs::write(
        dir.join("quint"),
        format!("#!/bin/sh\n{quint_body}\nmkdir -p state/emit\ntouch state/emit/holder_Quint.tla\nprintf 'INIT q_init\\nINVARIANT q_inv_Safe\\n' > state/emit/holder_Quint.cfg\n"),
    )
    .unwrap();
    fs::write(dir.join("tlx"), format!("#!/bin/sh\n{tlx_body}\n")).unwrap();
    for program in ["quint", "tlx"] {
        fs::set_permissions(dir.join(program), fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir
}

fn rows(job: &Path) -> Vec<(u64, LevelRecord)> {
    crate::series::read_facts(&job.join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|RunnerFact::Level { sequence, record }| (sequence, record))
        .collect()
}

/// Run `request` in a new job directory and return it with its records and facts.
fn attempt(
    root: &Path,
    name: &str,
    engines: &Path,
    request: &ExecRequest,
) -> (PathBuf, Vec<(u64, LevelRecord)>, ExecFacts) {
    let job = root.join(name);
    fs::create_dir_all(job.join("model")).unwrap();
    fs::write(job.join("exec.json"), serde_json::to_vec(request).unwrap()).unwrap();
    crate::exec(&job, engines).unwrap();
    let facts = serde_json::from_slice(&fs::read(job.join("state/facts.json")).unwrap()).unwrap();
    (job.clone(), rows(&job), facts)
}

#[test]
fn a_quint_job_records_a_level_series_like_a_tla_job() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = engines(root.path(), LEVELS, "");
    let mut seen = Vec::new();
    for kind in [Kind::Tla, Kind::Quint] {
        let (_, rows, facts) = attempt(
            root.path(),
            &format!("{kind:?}"),
            &engines,
            &request(kind, 30),
        );
        let sequences: Vec<_> = rows.iter().map(|(sequence, _)| *sequence).collect();
        assert_eq!(sequences, [1, 2, 3], "{kind:?}: one sequence from 1");
        let records: Vec<_> = rows.into_iter().map(|(_, record)| record).collect();
        assert_eq!(records[1].counts.distinct, 15);
        assert_eq!(records[2].resources.engine_accounted, Some(1_572_864));
        assert_eq!(facts.exit_status, Some(0));
        assert!(!facts.cap_exhausted && facts.cap_reason.is_none());
        seen.push((shapes(&records), facts.tla));
    }
    assert_eq!(seen[0], seen[1], "the two kinds record the same");
}

#[test]
fn a_quint_job_at_its_cap_pauses_with_the_same_report_as_a_tla_job() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let body = format!("{LEVELS}\nsleep 1\n{CHECKPOINTS}");
    let engines = engines(root.path(), &body, "");
    let mut seen = Vec::new();
    for kind in [Kind::Tla, Kind::Quint] {
        let (_, rows, facts) = attempt(
            root.path(),
            &format!("{kind:?}"),
            &engines,
            &request(kind, 1),
        );
        assert!(facts.cap_exhausted, "{kind:?}: {facts:?}");
        let reason = facts.cap_reason.clone().unwrap();
        assert!(reason.starts_with("at its 1s cap; checkpoint "), "{reason}");
        let probe = facts.tla.probe.clone().unwrap();
        assert_eq!(
            (probe.queue_percent, probe.growth_percent, probe.expanding),
            (46, Some(26), true),
            "{kind:?}: the pause carries the probe verdict"
        );
        assert!(facts.tla.checkpoint.is_some());
        let records: Vec<_> = rows.into_iter().map(|(_, record)| record).collect();
        // The checkpoint's age differs from run to run.
        let reason = reason.split(" (").next().unwrap().to_string();
        seen.push((shapes(&records), reason, facts.tla));
    }
    assert_eq!(seen[0], seen[1], "the two kinds report the same pause");
}

fn copy(from: &Path, to: &Path) {
    let status = std::process::Command::new("cp")
        .arg("-R")
        .args([from, to])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn a_quint_job_resumes_and_continues_its_series() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let first_engine = engines(
        root.path(),
        &format!("{LEVELS}\nsleep 1\n{CHECKPOINTS}"),
        "",
    );
    let mut seen = Vec::new();
    for kind in [Kind::Tla, Kind::Quint] {
        let (job, rows, facts) = attempt(
            root.path(),
            &format!("{kind:?}-1"),
            &first_engine,
            &request(kind, 1),
        );
        let earlier: Vec<_> = rows.into_iter().map(|(_, record)| record).collect();
        // A resumed attempt starts in a fresh directory that holds only the kept emit directory
        // (a Quint job's) and gets the earlier attempts' series from the coordinator.
        let second = root.path().join(format!("{kind:?}-2"));
        fs::create_dir_all(second.join("state")).unwrap();
        if matches!(kind, Kind::Quint) {
            copy(&job.join("state/emit"), &second.join("state"));
        }
        let mut resumed = request(kind, 100);
        resumed.prior_levels.clone_from(&earlier);
        resumed.prior_running_ms = facts.elapsed_ms.saturating_add(2);
        resumed.recovery = Some(Recovery {
            cpus: 1,
            fingerprint: None,
        });
        let next = engines(
            &root.path().join(format!("{kind:?}-engines")),
            "sleep 0.1\necho 'Progress(5) at now: 50 states generated, 25 distinct states found, 9 states left on queue.'\nsleep 0.1",
            "echo prepared again >> state/prepared",
        );
        let (second, rows, _) = attempt(root.path(), &format!("{kind:?}-2"), &next, &resumed);
        assert!(
            !second.join("state/prepared").exists(),
            "{kind:?}: the kept emit directory is reused, not compiled again"
        );
        let later: Vec<_> = rows.iter().map(|(sequence, _)| *sequence).collect();
        assert_eq!(later, [1, 2], "{kind:?}: this attempt numbers from 1");
        let later: Vec<_> = rows.into_iter().map(|(_, record)| record).collect();
        assert_eq!(later[0].kind, "resume");
        assert_eq!(later[0].counts.depth, 3, "the series continues");
        assert_eq!(
            (later[1].from_depth, later[1].to_depth, later[1].size),
            (4, 5, 10)
        );
        assert!(later[0].running_ms >= resumed.prior_running_ms);
        seen.push(shapes(&later));
    }
    assert_eq!(seen[0], seen[1], "the two kinds continue alike");
}

#[test]
fn a_quint_job_records_rows_while_it_prepares() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    // A one-second heartbeat and a two and a half second preparation, not ten and eleven.
    crate::supervisor::SHORT_HEARTBEAT.set(Some(std::time::Duration::from_secs(1)));
    let engines = engines(root.path(), LEVELS, "sleep 2.5");
    let (_, rows, facts) = attempt(root.path(), "quint", &engines, &request(Kind::Quint, 60));
    let first = &rows[0].1;
    assert_eq!(first.kind, "heartbeat", "{rows:?}");
    assert!(first.running_ms >= 1_000, "{first:?}");
    assert!(!first.counts_known, "no level has been reached yet");
    assert!(facts.elapsed_ms >= 2_500, "preparation counts as running");
    assert_eq!(rows.iter().filter(|(_, r)| r.kind == "level").count(), 2);
}

#[test]
fn a_quint_job_stops_preparing_if_recording_fails() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    // The spool opens fine; the compiler then makes it unwritable before its first heartbeat. The
    // heartbeat is half a second and the compiler would run on for two, not ten and twelve.
    crate::supervisor::SHORT_HEARTBEAT.set(Some(std::time::Duration::from_millis(500)));
    let engines = engines(
        root.path(),
        LEVELS,
        "touch quint-ran\nmkdir state/series.facts.jsonl\nsleep 2\ntouch quint-continued",
    );
    let job = root.path().join("quint");
    fs::create_dir_all(job.join("model")).unwrap();
    let request = request(Kind::Quint, 60);
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    assert!(crate::exec(&job, &engines).is_err());
    crate::clock::sleep_blocking(std::time::Duration::from_millis(2200));
    assert!(job.join("quint-ran").exists());
    assert!(
        !job.join("quint-continued").exists(),
        "the compiler was stopped"
    );
}
