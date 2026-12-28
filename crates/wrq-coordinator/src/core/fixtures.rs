//! Disposable coordinator state for HTTP tests and local previews.
use crate::{Coordinator, Request, Source, SqliteStore, Store, Submission};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{io::Write, path::Path};
use wrq_runner::{Outcome, Phase};

/// Build the single queued job used by the HTTP tests.
pub fn basic(root: &Path) -> Result<Coordinator<SqliteStore>> {
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )?;
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite"))?,
        root.into(),
        config,
        120_000,
    )?;
    submit(&mut coordinator, container_submission("job-1")?, 1000)?;
    Ok(coordinator)
}

/// The length of the preview's log.
const PREVIEW_LOG_LINES: u64 = 500_000;

/// Build a mixed set of jobs and a 500,000-line log for a local preview.
pub fn preview(root: &Path) -> Result<Coordinator<SqliteStore>> {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'")?;
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite"))?,
        root.into(),
        config,
        120_000,
    )?;
    submit(&mut coordinator, container_submission("job-1")?, 1000)?;
    coordinator.state.ledger.admit_all();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .context("missing running fixture")?
        .phase = Phase::Running;
    submit(&mut coordinator, container_submission("job-2")?, 2000)?;
    submit(&mut coordinator, container_submission("job-3")?, 3000)?;
    coordinator
        .state
        .ledger
        .withdraw(&wrq_core::JobId::new("job-3"));
    let finished = coordinator
        .state
        .jobs
        .get_mut("job-3")
        .context("missing finished fixture")?;
    finished.phase = Phase::Ended;
    finished.outcome = Some(Outcome::Passed);
    finished.written_bytes = Some(1_610_612_736);
    finished.ended_ms = Some(4000);
    submit(&mut coordinator, tla_submission()?, 4000)?;
    submit(&mut coordinator, quint_submission()?, 5000)?;
    running_tla(&mut coordinator)?;
    long_log(root, "Running", PREVIEW_LOG_LINES)?;
    Ok(coordinator)
}

/// Make the preview's TLA and Quint jobs run, each with a level series whose queue grows and then shrinks.
fn running_tla(coordinator: &mut Coordinator<SqliteStore>) -> Result<()> {
    let level = |depth: u64| {
        let distinct = depth * depth * 100;
        wrq_runner::LevelRecord {
            kind: "level".into(),
            from_depth: depth,
            to_depth: depth,
            size: depth * depth * 100 - (depth - 1) * (depth - 1) * 100,
            counts: wrq_runner::Counts {
                depth,
                generated: distinct * 4,
                distinct,
                queue: depth * (300 - depth) * 40,
            },
            level_baseline: wrq_runner::Counts::default(),
            counts_known: true,
            running_ms: depth * 1000,
            resolution_ms: 10_000,
            coarse: false,
            merged: false,
            resumes: 0,
            wall_ms: 0,
            resources: preview_resources(depth),
        }
    };
    let jobs = coordinator
        .state
        .jobs
        .values_mut()
        .filter(|job| job.tla.is_some())
        .collect::<Vec<_>>();
    anyhow::ensure!(jobs.len() == 2, "missing TLA or Quint fixture");
    for job in jobs {
        job.phase = Phase::Running;
        job.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: (1..=200).map(level).collect(),
            level_sequence: 200,
            facts: None,
            host: "fixture".into(),
            started_ms: crate::service::now().saturating_sub(200_000),
            ended_ms: None,
            memory_limit: 1 << 30,
            usage: wrq_runner::ResourceUse::default(),
            last_output_ms: None,
            steps: vec![],
            diagnostics: vec![],
            series: vec![],
            cpu_history: crate::model::CpuHistory::default(),
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
    }
    earlier_runs(coordinator)
}

/// What the preview's engine holds at `depth`: memory and disk that grow with the levels.
fn preview_resources(depth: u64) -> wrq_runner::LevelResources {
    wrq_runner::LevelResources {
        memory_current: Some((1 << 30) + depth * (20 << 20)),
        disk_bytes: depth * (10 << 20),
        ..wrq_runner::LevelResources::default()
    }
}

/// Earlier runs of each preview model's configuration, for its comparison: a faster and a slower
/// tlx run, a TLC run that prints once a minute (a record of twenty levels), and a run of a changed
/// spec, which is not comparable. Each has 300 levels, more than the preview's job has reached.
fn earlier_runs(coordinator: &mut Coordinator<SqliteStore>) -> Result<()> {
    let now = crate::service::now();
    let models: Vec<_> = coordinator
        .state
        .jobs
        .values()
        .filter_map(|job| {
            let input = job.tla.as_ref()?;
            let key = crate::RunKey {
                project: job.source.project.clone(),
                job: job.name.clone(),
                configuration: input.configuration.clone(),
            };
            Some((key, job.source.clone(), job.run.clone()))
        })
        .collect();
    // (name, milliseconds per level, levels per record, spec changed)
    let runs = [
        ("fast", 900, 1, false),
        ("slow", 1300, 1, false),
        ("tlc", 1100, 20, false),
        ("changed", 700, 1, true),
    ];
    for (key, source, track) in models {
        for (hours, (name, per_level, step, changed)) in (1..).zip(runs) {
            let series: Vec<_> = (0..300 / step)
                .map(|record| {
                    let to_depth = (record + 1) * step;
                    let distinct = to_depth * to_depth * 100;
                    wrq_runner::LevelRecord {
                        kind: "level".into(),
                        from_depth: to_depth - step + 1,
                        to_depth,
                        size: distinct - (to_depth - step) * (to_depth - step) * 100,
                        counts: wrq_runner::Counts {
                            depth: to_depth,
                            generated: distinct * 4,
                            distinct,
                            queue: to_depth * (300 - to_depth) * 40,
                        },
                        level_baseline: wrq_runner::Counts::default(),
                        counts_known: true,
                        running_ms: to_depth * per_level,
                        resolution_ms: if step > 1 { 60_000 } else { 10_000 },
                        coarse: step > 1,
                        merged: false,
                        resumes: 0,
                        wall_ms: 0,
                        resources: preview_resources(to_depth),
                    }
                })
                .collect();
            let ended_ms = now.saturating_sub(hours * 3_600_000);
            let entry = crate::RunEntry {
                run: format!("preview-{}-{name}", key.configuration),
                key: key.clone(),
                job_id: format!("preview-{name}"),
                engine: if step > 1 { "tlc" } else { "tlx" }.into(),
                identity: "preview".into(),
                spec_hash: if changed {
                    Some("changed".into())
                } else {
                    track.spec_hash.clone()
                },
                config_hash: track.config_hash.clone(),
                size: Some(wrq_core::Size::Small),
                host: "fixture".into(),
                source: source.clone(),
                started_ms: ended_ms.saturating_sub(300 * per_level),
                ended_ms,
                outcome: Outcome::Passed,
                complete: true,
                running_ms: 300 * per_level,
                counts: series
                    .last()
                    .map(|record| record.counts)
                    .unwrap_or_default(),
                peak_memory: (1 << 30) + 300 * (20 << 20),
                peak_disk: 300 * (10 << 20),
                written_bytes: None,
                paused_ms: 0,
            };
            coordinator.store.record_run(&entry, &series)?;
        }
    }
    Ok(())
}

pub(crate) fn submit(
    coordinator: &mut Coordinator<SqliteStore>,
    submission: Submission,
    now: u64,
) -> Result<()> {
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, now)?;
    Ok(())
}

pub(crate) fn container_submission(id: &str) -> Result<Submission> {
    container_submission_with_compose(id, "services: {job: {}}")
}

pub(crate) fn container_submission_with_compose(id: &str, compose: &str) -> Result<Submission> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "hello", &b"hello"[..])?;
    header.set_size(compose.len() as u64);
    header.set_cksum();
    tar.append_data(&mut header, "compose.yml", compose.as_bytes())?;
    Ok(Submission { id: id.into(), source: Source { project: "test".into(), worktree: "/a".into(), agent: Some("agent".into()), branch: None, repository: None, owner: None, },
        job_file: "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'".into(),
        name: "gate".into(), args: vec![], archive: STANDARD.encode(tar.into_inner()?.finish()?), lease: Some("secret".into()), lease_window_ms: None, rerun_on_loss: false, critical: false, no_cache: false, tla: None, expect_source_sha256: None })
}

pub(crate) fn tla_submission() -> Result<Submission> {
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: "model/Spec.tla".into(),
                bytes: b"---- MODULE Spec ----\n====".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: b"\\* must fail Safety\nINVARIANT Safety".to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )?;
    let id = wrq_core::tla_id(&wrq_core::tla_manifest("Spec", &contents, &[], "tlx abc"));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball()?)?;
    Ok(Submission {
        id,
        source: container_submission("unused")?.source,
        job_file: "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into(),
        name: "model".into(),
        args: vec![],
        archive: STANDARD.encode(encoder.finish()?),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "tlx abc".into(),
        }),
        expect_source_sha256: None,
    })
}

/// The Quint twin of `tla_submission`: the holder model, with the same limits and size.
fn quint_submission() -> Result<Submission> {
    let text = "[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']";
    let file = wrq_core::JobFile::parse(text)?;
    let job = file.quint("model")?.context("missing Quint fixture")?;
    let contents = wrq_core::TlaContents::new(
        vec![wrq_core::TlaFile {
            path: "model/holder.qnt".into(),
            bytes: b"module holder {}".to_vec(),
        }],
        wrq_core::TlaLimits::default(),
    )?;
    let identity = "tlx abc; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4";
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball()?)?;
    let mut submission = tla_submission()?;
    submission.id = wrq_core::tla_id(&wrq_core::tla_manifest(
        &job.module,
        &contents,
        &job.identity_options("holder.qnt"),
        identity,
    ));
    submission.job_file = text.into();
    submission.archive = STANDARD.encode(encoder.finish()?);
    submission.tla = Some(wrq_core::TlaInput {
        configuration: "holder.qnt".into(),
        size: None,
        identity: identity.into(),
    });
    Ok(submission)
}

/// Write a log of `lines` records (at least five), every `lines / 5`th a "Needle" line, for the HTTP
/// window tests; the preview uses 500,000.
pub fn long_log(root: &Path, phase: &str, lines: u64) -> Result<()> {
    let attempt: wrq_runner::Attempt = serde_json::from_value(serde_json::json!({
        "id": "job-1",
        "host": "fixture",
        "project_name": "wrq-job-1",
        "tree": ".",
        "compose": "compose.yml",
        "service": "job",
        "source_project": "fixture",
        "source_worktree": "/fixture",
        "cpu_ids": [0],
        "memory_limit": 134_217_728,
        "phase": phase,
        "outcome": null,
        "started_ms": 1000,
        "ended_ms": null,
        "timeout_ms": 60_000,
        "boot_id": "fixture",
        "outputs": [],
        "stop_reason": null,
        "cleaned": false,
        "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
        "last_output_ms": null,
        "steps": [],
        "diagnostics": [],
        "log": [],
        "next_log_sequence": lines,
        "omitted": 0,
        "seen": {},
    }))?;
    let mut log_lines = Vec::with_capacity(usize::try_from(lines).unwrap_or(0));
    let needle_every = (lines / 5).max(1);
    for index in 0..lines {
        let stream = if index % 2 == 0 {
            wrq_runner::Stream::Stdout
        } else {
            wrq_runner::Stream::Stderr
        };
        let prefix = if index % needle_every == 0 {
            "Needle "
        } else {
            "line "
        };
        log_lines.push(wrq_runner::LogLine {
            sequence: index + 1,
            newline: true,
            timestamp_ms: 1000 + index,
            service: "job".into(),
            stream,
            text: format!("{prefix}{index}"),
        });
    }
    wrq_runner::save_attempt_with_logs_to_db(&root.join("attempts"), &attempt, &log_lines)?;
    Ok(())
}
