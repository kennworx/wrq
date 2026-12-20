//! Prototype-compatible public records. Input archives, lease secrets and local storage paths
//! never cross the HTTP interface.
#![expect(
    clippy::indexing_slicing,
    reason = "JSON field access is on objects created in this module"
)]
use crate::{Job, State};
use anyhow::Result;
use serde_json::{json, Value};
use std::fmt::Write as _;
use wrq_core::{JobFile, JobId, JobKind, Size};
use wrq_runner::{PauseKind, Phase};

#[path = "../ended/ended_page_list.rs"]
pub(crate) mod ended_page_list;

/// Fields present in every prototype job-list record, regardless of job kind.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CommonListRecord {
    pub(crate) id: String,
    name: String,
    pub(crate) kind: String,
    state: String,
    hold: Option<String>,
    pause_requested: bool,
    stopping_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build_waiting: Option<String>,
    pub(crate) pause: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_steps: Option<[String; 4]>,
    pub(crate) outcome: Option<String>,
    priority: i32,
    pub(crate) source: crate::Source,
    forgejo: Option<Value>,
    #[serde(skip)]
    pub(crate) recorded_forge_name: Option<String>,
    host: Option<String>,
    pub(crate) cpus: u32,
    platforms: Option<Vec<String>>,
    cpu_ids: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cpu_series: Vec<wrq_api::types::CpuSample>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_reading_reason: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    cpu_reading_partial: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) cleaning_up: bool,
    pool_size: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pool_lent: bool,
    pub(crate) mem_gib: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_bytes: Option<u64>,
    pub(crate) memory_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_rounding: Option<String>,
    queued_s_ago: u64,
    pub(crate) cap_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enforced_cap_s: Option<u64>,
    #[serde(skip)]
    pub(crate) observed_cap_s: Option<u64>,
    pub(crate) lines: u64,
    live: bool,
    container_count: Option<usize>,
    exit_code: Option<i32>,
    expected: Option<String>,
    note: Option<String>,
    submitted_ms: u64,
    ended_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_tree_sha256: Option<String>,
    #[serde(flatten)]
    pub(crate) model: Option<ModelListFields>,
    #[serde(skip)]
    pub(crate) attempt_times: Option<(u64, Option<u64>)>,
    #[serde(skip)]
    pub(crate) unstarted_container_memory: Option<u64>,
    #[serde(skip)]
    pub(crate) selected_host: Option<String>,
    #[serde(skip)]
    pub(crate) display_host: Option<String>,
    #[serde(skip)]
    pub(crate) model_config: Option<crate::jobs::ModelConfig>,
    #[serde(skip)]
    pub(crate) stopping_ms: Option<u64>,
    #[serde(skip)]
    pub(crate) cap_running: Option<(u64, u64)>,
    #[serde(skip)]
    pub(crate) log: Option<(u64, bool)>,
    #[serde(skip)]
    pub(crate) detail: Option<Box<DetailFields>>,
}

fn add_cpu_rounding(value: &mut Value, job: &crate::Job) {
    if let Some(rounding) = job
        .admitted
        .as_ref()
        .and_then(|admitted| admitted.cpu_rounding.as_ref())
    {
        value["cpu_rounding"] = json!(rounding);
    }
}

pub(crate) struct DetailFields {
    pub(crate) figures: crate::http_figures::Input,
    pub(crate) value: Value,
    pub(crate) last_output_ms: Option<u64>,
    pub(crate) timeout_secs: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ModelListFields {
    spec: String,
    size: String,
    cache_id: String,
    pub(crate) workers: u32,
    checkpoint_workers: Option<u32>,
}

fn job_note(job: &Job, load_freeze: Option<&str>) -> Option<String> {
    let reason = match &job.outcome {
        Some(wrq_runner::Outcome::Error(reason)) => Some(reason.as_str()),
        _ => None,
    };
    let start_confirmation = job.start_confirmation_note();
    job_notes(
        [
            reason,
            lease_expiry_note(job.lease_expired),
            job.fault.as_deref(),
            job.image_build_warning.as_deref(),
            job.manager_note.as_deref(),
            load_freeze,
            start_confirmation.as_deref(),
        ],
        job.attempt.iter().flat_map(|attempt| &attempt.diagnostics),
    )
}

fn lease_expiry_note(expired: bool) -> Option<&'static str> {
    expired.then_some("foreground lease expired: client did not reconnect")
}

fn job_notes<'a, const N: usize>(
    notes: [Option<&'a str>; N],
    diagnostics: impl IntoIterator<Item = &'a String>,
) -> Option<String> {
    let logs = diagnostics.into_iter().filter_map(|item| {
        if item.starts_with("log capture failed: ") || item.starts_with("forgejo task ") {
            Some(item.as_str())
        } else {
            item.strip_prefix("supervisor failure: ")
        }
    });
    let notes: Vec<_> = notes.into_iter().flatten().chain(logs).collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

fn job_ledger<'a>(state: &'a State, job: &Job) -> Option<&'a wrq_core::Ledger> {
    state.pool.as_ref().map_or(Some(&state.ledger), |pool| {
        pool.hosts
            .get(job.host.as_deref()?)
            .map(|host| &host.ledger)
    })
}

fn load_freeze_note(state: &State, job: &Job, now: u64) -> Option<String> {
    let ledger = job_ledger(state, job)?;
    let mut note = ledger
        .load_freeze_reason(&JobId::new(&job.id), now)
        .unwrap_or_default();
    if job.is_ci()
        && (!note.is_empty()
            || job
                .attempt
                .as_ref()
                .is_some_and(|a| a.overload_freeze.is_some()))
    {
        if !note.is_empty() {
            note.push_str("; ");
        }
        use crate::forge_adapter::Forgejo;
        let cap = if let Some(gh) = &job.github_ci {
            ledger
                .config()
                .ci_freeze_cap_secs_for(gh.forge_name.as_deref())
        } else if let Some(gl) = &job.gitlab_ci {
            ledger
                .config()
                .ci_freeze_cap_secs_for(gl.forge_name.as_deref())
        } else if let Some(gt) = &job.gitea_ci {
            ledger
                .config()
                .ci_freeze_cap_secs_for(gt.forge_name.as_deref())
        } else if Forgejo::uses_registration_secret(job) {
            Forgejo::job_config(state, job)
                .map(|config| config.freeze_cap_secs.get())
                .unwrap_or_else(|| ledger.config().ci_freeze_cap_secs())
        } else {
            ledger.config().ci_freeze_cap_secs()
        };
        let forge_label = if job.github_ci.is_some() {
            "GitHub's"
        } else if job.gitlab_ci.is_some() {
            "GitLab's"
        } else if job.gitea_ci.is_some() {
            "Gitea's"
        } else {
            "Forgejo's"
        };
        write!(
            note,
            "CI load freeze limited to {cap} s per attempt; {forge_label} timeout keeps running"
        )
        .expect("writing to a String cannot fail");
    }
    (!note.is_empty()).then_some(note)
}

pub(crate) fn job(state: &State, job: &Job, host: &str, detail: bool) -> Result<Value> {
    job_at(state, job, host, detail, crate::service::now())
}

fn add_io_sizes(value: &mut Value, job: &Job, attempt: Option<&crate::AttemptStatus>) {
    let written = if matches!(job.phase, Phase::Running | Phase::Stopping) {
        attempt.and_then(|attempt| attempt.usage.written_bytes)
    } else {
        job.written_bytes
    };
    if let Some(written_bytes) = written {
        value["written_bytes"] = json!(written_bytes);
    }
    if let Some(log_bytes) = job.log_bytes {
        value["log_bytes"] = json!(log_bytes);
    }
}

pub(crate) fn hide_build_wait(
    value: &mut Value,
    waits: &std::collections::BTreeMap<wrq_core::JobId, String>,
    id: &str,
) {
    if value.get("build_waiting").is_some()
        && waits
            .get(&wrq_core::JobId::new(id))
            .is_some_and(|reason| reason.starts_with(crate::service::AdmissionWait::PREFIX))
    {
        value
            .as_object_mut()
            .expect("job record is an object")
            .remove("build_waiting");
    }
}

pub(crate) fn job_at(
    state: &State,
    job: &Job,
    host: &str,
    detail: bool,
    now: u64,
) -> Result<Value> {
    let mut value = job_fields_at(state, job, host, detail, now)?;
    hide_build_wait(&mut value, &state.service_waits, &job.id);
    Ok(value)
}

// Keep the build observation in cached fields; the service fence belongs to the snapshot.
pub(crate) fn job_fields_at(
    state: &State,
    job: &Job,
    host: &str,
    detail: bool,
    now: u64,
) -> Result<Value> {
    let file = JobFile::parse_saved(&job.job_file)?;
    let kind = file.kind(&job.name)?;
    let tla = file.tla(&job.name)?;
    let quint = file.quint(&job.name)?;
    let mut cap_s = None;
    // A TLA and a Quint job differ in how their size is declared and in what they check, not in
    // what the page shows of them: both read their size from the ledger of the job's host.
    let model = tla
        .map(|declaration| {
            (
                JobKind::Tla,
                tla_size(job, declaration),
                declaration.priority,
                declaration.spec.as_str(),
            )
        })
        .or_else(|| {
            quint.map(|declaration| {
                (
                    JobKind::Quint,
                    quint_size(job, declaration),
                    declaration.priority,
                    declaration.module.as_str(),
                )
            })
        });
    let memory_cap = state.memory_cap(job);
    let mut note = memory_cap.map(|cap| cap.to_string());
    let (cpus, memory_gib, priority, job_kind) =
        if let Some((job_kind, selected, priority, _)) = model {
            let (cpus, memory_mib, cap, model_note) = model_figures(state, job, selected);
            note = model_note;
            cap_s = cap;
            (
                cpus,
                gib(memory_mib.saturating_mul(1 << 20)),
                priority,
                job_kind,
            )
        } else {
            let declaration = file.job(&job.name)?;
            let total = declaration.resources;
            let memory = job.retained_memory_bytes().or_else(|| {
                state
                    .queued_tmpfs_memory_mib(job)
                    .map(|mib| mib.saturating_mul(1 << 20))
            });
            (
                total.cpus,
                gib(memory.unwrap_or_else(|| {
                    memory_cap.map_or(total.memory.bytes(), |cap| cap.cap_mib << 20)
                })),
                declaration.priority,
                JobKind::Container,
            )
        };
    let attempt = job.attempt.as_ref();
    let position = state
        .waiting_ids()
        .iter()
        .position(|id| id == &JobId::new(&job.id))
        .map(|index| index + 1);
    let elapsed = attempt.map_or(0, |attempt| {
        attempt
            .ended_ms
            .unwrap_or(now)
            .saturating_sub(attempt.started_ms)
            / 1000
    });
    let mut value = json!({
        "id":job.id, "name":job.name, "kind":kind.as_str(), "state":job_state(job), "hold":job.held, "pause_requested":job.pause_requested,
        "stopping_s":job.stopping_ms.filter(|_| job.phase == Phase::Stopping).map(|since| now.saturating_sub(since) / 1000),
        "pause":Value::Null, "outcome":job.outcome.as_ref().map(outcome), "priority":job.priority.or_else(|| priority.and_then(|priority| i32::try_from(priority).ok())).unwrap_or(job_kind.default_priority()),
        "source":job.source, "forgejo":job.forgejo.as_ref().map(forge_view), "host":attempt.map_or(job.host.as_deref().unwrap_or(host), |attempt| &attempt.host), "cpus":cpus, "platforms":job.platforms,
        "cpu_ids":job.cpu_ids, "pool_size":job.admitted.as_ref().and_then(|admitted| admitted.pool_size), "mem_gib":memory_gib, "memory_note":note, "queued_s_ago":now.saturating_sub(job.submitted_ms)/1000,
        "elapsed_s":elapsed, "cap_s":cap_s, "position":position, "lines":0, "live":job.phase != Phase::Ended,
        "container_count":attempt.and_then(|attempt| attempt.usage.container_count),
        "exit_code":match job.outcome { Some(wrq_runner::Outcome::Failed(code)) => Some(code), _ => None },
        "expected":expected_text(job, quint),
        "note":job_note(job, load_freeze_note(state, job, now).as_deref()), "submitted_ms":job.submitted_ms, "ended_ms":job.ended_ms.or_else(|| attempt.and_then(|attempt| attempt.ended_ms)),
    });
    add_live_cpu_view(&mut value, job, detail, now);
    if let Some(source) = &job.forgejo {
        let names = crate::forge_adapter::ForgeNames::capture(state);
        set_forge_name(
            &mut value,
            names.visible(source.forge_name.as_deref(), detail),
        );
    }
    if job.freeze_ready() {
        value["freeze_ready"] = json!(true);
    }
    if job.phase == Phase::Queued {
        if let Some(reason) = crate::image_admission::waiting(job) {
            value["build_waiting"] = json!(reason);
        }
    }
    if let Some(enforced) = attempt
        .and_then(|a| a.timeout_ms)
        .filter(|ms| *ms != u64::MAX)
        .map(|ms| ms / 1000)
    {
        if cap_s.is_some_and(|size_cap| size_cap != enforced) {
            value["enforced_cap_s"] = json!(enforced);
        }
    }
    if matches!(job.phase, Phase::Running | Phase::Stopping) {
        if let Some(path) = attempt.and_then(|attempt| attempt.scratch_dir.as_ref()) {
            value["scratch_dir"] = json!(path);
        }
    }
    add_io_sizes(&mut value, job, attempt);
    if let Some(archive_sha256) = &job.archive_sha256 {
        value["archive_sha256"] = json!(archive_sha256);
    }
    if let Some(source_tree_sha256) = &job.source_tree_sha256 {
        value["source_tree_sha256"] = json!(source_tree_sha256);
    }
    if job
        .admitted
        .as_ref()
        .is_some_and(|admitted| admitted.pool_lent)
    {
        value["pool_lent"] = json!(true);
    }
    add_cpu_rounding(&mut value, job);
    if state.pool.is_some() && job.host.is_none() {
        value["host"] = Value::Null;
    }
    if let Some((pause, next_steps)) = pause_value(job, cap_s, now) {
        value["pause"] = pause;
        value["next_steps"] = json!(next_steps);
    }
    if let Some((_, selected, _, spec)) = model {
        value["spec"] = json!(spec);
        value["size"] = json!(selected.name());
        value["cache_id"] = json!(job.id);
        value["workers"] = json!(job.workers(cpus)?.workers);
        value["checkpoint_workers"] = json!(job.tlc_checkpoint_cpus()?);
    }
    if detail {
        value["declared_cpus"] = json!(job
            .admitted
            .as_ref()
            .map_or(cpus, |a| a.cpu_rounded_from.unwrap_or(a.cpus)));
        value["admitted_cpus"] = json!(job.admitted.as_ref().map(|a| a.cpus));
        // The service that runs the job's command, and the others it starts, for the log viewer.
        if let Ok(container) = file.job(&job.name) {
            value["service"] = json!(container.service);
            value["sidecars"] = json!(container.sidecars.keys().collect::<Vec<_>>());
        }
        job_detail(&mut value, job, now);
        if job.phase == Phase::Queued {
            if let Some(reason) = state.queued_reason(job) {
                value["waiting_for"] = json!(reason);
            }
        }
        add_lent_placement(&mut value, job, &state.ledger);
        if let Some(cap_s) = cap_s {
            value["tla"] = tla_panel(job, cap_s, now);
            if tla
                .zip(job.tla.as_ref())
                .is_some_and(|(declaration, input)| {
                    declaration.cfgs.iter().any(|cfg| {
                        cfg.name() == input.configuration && !cfg.settings(declaration).3
                    })
                })
            {
                value["tla"]["autosymmetry"] = json!(false);
            }
        }
    }
    Ok(value)
}

fn add_live_cpu_view(value: &mut Value, job: &Job, detail: bool, now: u64) {
    if job.is_cleaning_up() {
        value["cleaning_up"] = json!(true);
        return;
    }
    if let Some(reason) = job.cpu_reading_reason(now) {
        value["cpu_reading_reason"] = json!(reason);
        if job.cpu_reading_partial(now) {
            value["cpu_reading_partial"] = json!(true);
        }
    }
    if !detail && matches!(job_state(job), "running" | "stopping") {
        if let Some(attempt) = job.attempt.as_ref().filter(|a| !a.series.is_empty()) {
            value["cpu_series"] = json!(list_cpu_series(attempt));
        }
    }
}

fn forge_view(source: &crate::ForgeSource) -> Value {
    json!({
        "forge": source.forge, "project": source.project, "commit": source.commit,
        "run": source.run, "ref": source.r#ref, "run_url": source.run_url, "workflow_id": source.workflow_id,
        "actor": source.actor, "event": source.event,
    })
}

pub(crate) fn set_forge_name(value: &mut Value, name: Option<&str>) {
    if let Some(source) = value.get_mut("forgejo").and_then(Value::as_object_mut) {
        if let Some(name) = name {
            source.insert("forge_name".into(), json!(name));
        } else {
            source.remove("forge_name");
        }
    }
}

fn list_cpu_series(attempt: &crate::AttemptStatus) -> Vec<wrq_api::types::CpuSample> {
    if !attempt.cpu_history.is_empty() {
        let points = &attempt.cpu_history.points;
        let latest = attempt.series.last().filter(|sample| {
            points
                .last()
                .is_some_and(|point| point.0 < sample.timestamp_ms)
        });
        return points
            .iter()
            .copied()
            .chain(latest.map(|sample| (sample.timestamp_ms, sample.cpu_millis)))
            .map(|(timestamp_ms, cpu_millis)| cpu_point(attempt, timestamp_ms, cpu_millis))
            .collect();
    }
    // A saved attempt from before the summary was kept has only the recent detail samples.
    let count = attempt.series.len().min(60);
    let last = attempt.series.len().saturating_sub(1);
    (0..count)
        .filter_map(|i| {
            attempt
                .series
                .get(i * last / count.saturating_sub(1).max(1))
        })
        .map(|sample| cpu_point(attempt, sample.timestamp_ms, sample.cpu_millis))
        .collect()
}

fn cpu_point(
    attempt: &crate::AttemptStatus,
    timestamp_ms: u64,
    cpu_millis: u64,
) -> wrq_api::types::CpuSample {
    wrq_api::types::CpuSample {
        t: timestamp_ms.saturating_sub(attempt.started_ms) / 1000,
        cpu: cpu(cpu_millis),
    }
}

/// Why a paused job is paused: its kind and text, and for a stop at the cap the facts the owner decides by.
fn pause_value(job: &Job, cap_s: Option<u64>, now: u64) -> Option<(Value, [String; 4])> {
    let (Some(kind), Some(wrq_runner::Outcome::Paused(pause))) =
        (job.pause_kind(), job.outcome.as_ref())
    else {
        return None;
    };
    let mut value = json!({"kind":kind.name(), "text":pause.text});
    if let (PauseKind::Cap, Some(cap_s)) = (kind, cap_s) {
        value["tla"] = cap_facts(job, cap_s, now);
    }
    Some((value, job.paused_report()?))
}

/// The CPUs, memory in MiB and time cap of a model check, and the note on them. A job holds what it
/// was admitted with, whatever a reload made of its size since; a queued one shows the config's
/// size as it would start now, and a record kept before the admission was recorded falls back to it.
pub(crate) fn model_figures(
    state: &State,
    job: &Job,
    selected: Size,
) -> (u32, u64, Option<u64>, Option<String>) {
    if let Some(admitted) = &job.admitted {
        return (admitted.cpus, admitted.memory_mib, admitted.cap_secs, None);
    }
    let ledger = state
        .pool
        .as_ref()
        .and_then(|pool| job.host.as_ref().and_then(|name| pool.hosts.get(name)))
        .map_or(&state.ledger, |host| &host.ledger);
    let size = ledger.config().size(selected);
    let memory = job
        .resume
        .as_ref()
        .and_then(|resume| resume.memory_mib)
        .unwrap_or(size.memory_mib);
    let note = if job.phase == Phase::Queued {
        Some("if started now".into())
    } else {
        job.attempt
            .as_ref()
            .map(|_| "not recorded at admission; shown from the current config".into())
    };
    // A TLC checkpoint fixes the CPUs a resume waits for, as the ledger holds them.
    let cpus = job
        .tlc_checkpoint_cpus()
        .ok()
        .flatten()
        .unwrap_or(size.cpus);
    (cpus, memory, Some(size.time_cap_secs), note)
}

pub(crate) fn add_lent_placement(value: &mut Value, job: &Job, ledger: &wrq_core::Ledger) {
    if let Some(placement) = job.lent_placement(ledger) {
        value["lent_placement"] = json!(placement);
    }
}

fn job_detail(value: &mut Value, job: &Job, now: u64) {
    let attempt = job.attempt.as_ref();
    value["lent_move"] = json!(job.lent_move);
    value["attempt_number"] = json!(job.attempt_number);
    value["attempts"] = json!(job.attempts);
    value["attempt_started_ms"] = json!(attempt.map(|attempt| attempt.started_ms));
    if let Some(attempt) =
        attempt.filter(|attempt| !attempt.usage.container_written_bytes.is_empty())
    {
        value["container_written_bytes"] = json!(attempt.usage.container_written_bytes);
    }
    value["steps"] = json!(attempt.map_or_else(Vec::new, |attempt| steps(
        &attempt.steps,
        attempt.started_ms
    )));
    value["series"] = json!(attempt.map_or_else(Vec::new, |attempt| {
        attempt
            .series
            .iter()
            .map(|sample| {
                json!({
                    "t":sample.timestamp_ms.saturating_sub(attempt.started_ms)/1000,
                    "cpu":cpu(sample.cpu_millis), "mem_gib":gib(sample.memory),
                    "containers":sample.containers
                })
            })
            .collect::<Vec<_>>()
    }));
    value["last_output_s_ago"] = json!(attempt
        .and_then(|attempt| attempt.last_output_ms)
        .map(|time| now.saturating_sub(time) / 1000));
    value["peak_mem_gib"] = json!(attempt.map_or(0.0, |attempt| gib(attempt.usage.peak_memory)));
    value["oom_reason"] = json!(attempt.and_then(|attempt| attempt.oom_reason.as_deref()));
    if let Some(freeze) = attempt.and_then(|attempt| attempt.overload_freeze.as_ref()) {
        value["overload_frozen_ms"] = json!(freeze.elapsed_ms(job.ended_ms.unwrap_or(now)));
    }
}

/// What the job page's progress panel draws for a TLA or Quint job: the levels as
/// `[running_s, depth, generated, distinct, queue, size, memory_gib, disk_gib]` rows (`size` is the
/// new distinct states of the level, the memory null before a sample), the run's id, configuration
/// and hashes, which key its comparison with earlier runs, the running seconds of each resume, the running time so far, the counters and estimate, the time cap
/// (a resume's own timeout replaces the size's), whether the latest level is coarse, the probe,
/// and the sentence that stands in for a withheld estimate.
fn tla_panel(job: &Job, size_cap_s: u64, now: u64) -> Value {
    let attempt = job.attempt.as_ref();
    let disk = job.disk_use();
    let levels: Vec<_> = attempt
        .into_iter()
        .flat_map(|attempt| &attempt.level_series)
        .filter(|record| record.kind == "level" && record.counts_known)
        .collect();
    // Where each resume happened, in running seconds: the rate charts mark them.
    let resumes: Vec<_> = attempt
        .into_iter()
        .flat_map(|attempt| &attempt.level_series)
        .filter(|record| record.resumes > 0)
        .map(|record| record.running_ms / 1000)
        .collect();
    let progress = attempt.and_then(|attempt| wrq_runner::progress_tla(&attempt.level_series));
    let estimate_note = progress.and_then(|progress| match progress.estimate {
        wrq_runner::Estimate::Withheld { reason } => Some(reason.message()),
        wrq_runner::Estimate::Eta { .. } => None,
    });
    // The cap applies to running time across resumes, as the supervisor counts it: the earlier
    // attempts' plus this one's, and never behind the latest level.
    let running_ms = job
        .prior_running_ms
        .saturating_add(attempt.map_or(0, |attempt| {
            attempt
                .ended_ms
                .unwrap_or(now)
                .saturating_sub(attempt.started_ms)
        }))
        .max(levels.last().map_or(0, |record| record.running_ms));
    json!({
        "running_s": running_ms / 1000,
        "levels": levels.iter().map(|record| json!([
            record.running_ms / 1000, record.counts.depth, record.counts.generated,
            record.counts.distinct, record.counts.queue, record.size,
            record.resources.memory_current.or(record.resources.memory_peak).map(gib),
            gib(record.resources.disk_bytes),
        ])).collect::<Vec<_>>(),
        "run": json!({
            "id": job.run_id(),
            "configuration": job.tla.as_ref().map(|input| &input.configuration),
            "spec_hash": job.run.spec_hash,
            "config_hash": job.run.config_hash,
        }),
        "resumes": resumes,
        "progress": progress,
        "estimate_note": estimate_note,
        "coarse": levels.last().is_some_and(|record| record.coarse),
        "cap_s": attempt.and_then(|a| a.timeout_ms).map(|ms| ms / 1000)
            .or_else(|| job.resume.as_ref().and_then(|resume| resume.timeout_secs)).unwrap_or(size_cap_s),
        "disk_gib": disk.map(|disk| gib(disk.bytes)),
        "disk_cap_gib": disk.map(|disk| gib(disk.cap_bytes)),
        "probe": attempt.and_then(|attempt| attempt.facts.as_ref()).and_then(|facts| facts.tla.probe.as_ref()),
    })
}

/// What the list shows of a job stopped at its cap, for the owner's decision: the cap it stopped at,
/// the running time it used, the probe's verdict and the estimate. The level series stays on the
/// job page.
fn cap_facts(job: &Job, size_cap_s: u64, now: u64) -> Value {
    let panel = tla_panel(job, size_cap_s, now);
    json!({
        "running_s": panel["running_s"], "cap_s": panel["cap_s"], "probe": panel["probe"],
        "progress": panel["progress"], "estimate_note": panel["estimate_note"],
    })
}

pub(crate) fn quint_size(job: &Job, declaration: &wrq_core::QuintJob) -> Size {
    job.size
        .or_else(|| job.tla.as_ref().and_then(|input| input.size))
        .or(declaration.size)
        .unwrap_or(Size::Small)
}

pub(crate) fn tla_size(job: &Job, declaration: &wrq_core::TlaJob) -> Size {
    let input = job.tla.as_ref();
    job.size
        .or_else(|| input.and_then(|input| input.size))
        .or_else(|| {
            input
                .and_then(|input| {
                    declaration
                        .cfgs
                        .iter()
                        .find(|cfg| cfg.name() == input.configuration)
                })
                .and_then(|cfg| cfg.settings(declaration).0)
        })
        .or(declaration.size)
        .unwrap_or(Size::Small)
}

fn steps(events: &[wrq_runner::Step], started_ms: u64) -> Vec<Value> {
    let mut steps: Vec<Value> = Vec::new();
    let mut events: Vec<_> = events.iter().collect();
    events.sort_by_key(|event| (event.timestamp_ms, event.status != "started"));
    for event in events {
        let previous = steps.iter_mut().rev().find(|step| {
            step["name"] == event.name && step["depth"] == event.depth && step["state"] == "running"
        });
        if event.status != "started" {
            if let Some(previous) = previous {
                previous["state"] = json!(step_state(&event.status));
                previous["duration_s"] = json!((event.timestamp_ms.saturating_sub(started_ms)
                    / 1000)
                    .saturating_sub(previous["started_s"].as_u64().unwrap_or(0)));
                continue;
            }
        }
        steps.push(json!({"depth":event.depth,"name":event.name,"state":step_state(&event.status),
            "started_s":event.timestamp_ms.saturating_sub(started_ms)/1000,"duration_s":null,"timestamp_ms":event.timestamp_ms,"line":null}));
    }
    steps
}

fn step_state(status: &str) -> &'static str {
    if status == "started" {
        "running"
    } else if status.starts_with("passed") {
        "passed"
    } else {
        "failed"
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display values use fractional CPUs"
)]
pub(crate) fn cpu(millis: u64) -> f64 {
    millis as f64 / 1000.0
}

fn write_size(bytes: u64) -> String {
    for (unit, scale) in [
        ("TB", 1_000_000_000_000_u64),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("KB", 1_000),
    ] {
        if bytes >= scale {
            let whole = bytes / scale;
            let tenth = (bytes % scale) * 10 / scale;
            return if tenth == 0 {
                format!("{whole} {unit}")
            } else {
                format!("{whole}.{tenth} {unit}")
            };
        }
    }
    format!("{bytes} B")
}

pub(crate) fn disk_writes_view(
    policy: &wrq_core::DiskPolicy,
    reading: Option<&wrq_core::DiskWriteReading>,
) -> Option<Value> {
    let device = policy.device.as_deref()?;
    let reading = reading.filter(|value| value.device == device);
    let today = reading.and_then(|value| value.written_today_bytes);
    let last = reading.and_then(|value| value.written_24h_bytes);
    let warn_bytes = policy.daily_write_warn.saturating_mul(1_000_000_000_000);
    let level = today.map(|value| if value > warn_bytes { "warn" } else { "ok" });
    let short: String = device.chars().take(64).collect();
    let text = format!(
        "disk {short}: written today {} (warn at {}), last ~24 h {}, level {}",
        today.map_or_else(
            || "unknown".into(),
            |bytes| format!("{} (approx., from the sampled hours)", write_size(bytes))
        ),
        write_size(warn_bytes),
        last.map_or_else(|| "unknown".into(), write_size),
        level.unwrap_or("unknown")
    );
    let mut value = json!({"device":short,"written_today_bytes":today,"written_24h_bytes":last,"window_secs":reading.and_then(|r| r.window_secs),"approximate":reading.and_then(|r| r.approximate),"warn_bytes":warn_bytes,"text":text});
    if let Some(level) = level {
        value["level"] = json!(level);
    }
    Some(value)
}

/// The host's tests pool as one block: its CPUs, how many of them running jobs hold (their declared
/// CPUs added up) and those jobs; null for a host with no pool.
fn tests_pool(ledger: &wrq_core::Ledger, now: u64) -> Value {
    let Some(pool) = ledger.config().tests_pool() else {
        return Value::Null;
    };
    let jobs: Vec<_> = ledger
        .running()
        .iter()
        .filter_map(|admission| {
            let share = admission.tests_pool.as_ref().filter(|share| !share.lent)?;
            Some((&admission.id, share.cpus))
        })
        .collect();
    json!({"cpus":pool.cpus, "size":pool.cpus.len(), "used":jobs.iter().map(|(_, cpus)| cpus).sum::<u32>(), "mode":"limit",
        "load":ledger.pool_load(&pool.cpus, now), "jobs":jobs.iter().map(|(id, cpus)| json!({"id":id, "cpus":cpus})).collect::<Vec<_>>()})
}

fn lent_pool(ledger: &wrq_core::Ledger, now: u64, ids: &[u32]) -> Value {
    let jobs: Vec<_> = ledger
        .running()
        .iter()
        .filter_map(|admission| {
            let share = admission.tests_pool.as_ref().filter(|share| share.lent)?;
            Some((&admission.id, share))
        })
        .collect();
    json!({"cpus":ids, "size":ids.len(), "used":jobs.iter().map(|(_, share)| share.cpus).sum::<u32>(), "mode":"limit",
        "load":ledger.pool_load(ids, now), "jobs":jobs.iter().map(|(id, share)| json!({"id":id, "cpus":share.cpus})).collect::<Vec<_>>()})
}

#[cfg(test)]
pub(crate) fn host(input: &crate::model::HostViewInput<'_>, host: &str) -> Value {
    let pool_view = input.pool.map(|pool| pool.waiting_view(input.holders));
    host_with_view(input, host, pool_view.as_ref())
}

// The public contract shows the full memory limit and no private admission fields.
fn public_admission(admission: &wrq_core::Admission) -> Value {
    let share = admission.tests_pool.as_ref().map(|share| {
        let mut value = json!({"ids": share.ids, "cpus": share.cpus, "mode": "limit"});
        if share.lent {
            value["lent"] = json!(true);
        }
        value
    });
    let mut value = json!({
        "id": admission.id, "cpus": admission.cpus, "borrowed": admission.borrowed,
        "memory_mib": admission.memory_mib, "tools_max_bytes": admission.tools_max_bytes,
        "tests_pool": share,
    });
    if let Some(rounded) = admission.cpu_rounded_from {
        value["cpu_rounded_from"] = json!(rounded);
    }
    value
}

pub(crate) fn host_with_view(
    input: &crate::model::HostViewInput<'_>,
    host: &str,
    pool_view: Option<&wrq_core::PoolWaitingView<'_>>,
) -> Value {
    let ledger = input
        .pool
        .and_then(|pool| pool.hosts.get(host))
        .map_or(input.ledger, |host| &host.ledger);
    let config = ledger.config();
    // A frozen job keeps its memory, though its CPUs are free.
    let held = ledger.held_memory_mib();
    let busy: std::collections::BTreeSet<_> = ledger
        .running()
        .iter()
        .flat_map(|admission| &admission.cpus)
        .collect();
    let cpus: Vec<_> = config.home(wrq_core::Side::Tla).iter().chain(config.home(wrq_core::Side::General)).map(|cpu| {
        let admission = ledger.running().iter().find(|admission| admission.cpus.contains(cpu));
        json!({"id":cpu, "job":admission.map(|admission| &admission.id), "borrowed":admission.is_some_and(|admission| admission.borrowed.contains(cpu))})
    }).collect();
    let waiting: Vec<_> = input
        .waiting_ids()
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            let numbers = match (pool_view, input.estimate_timings) {
                (Some(view), Some(timings)) => view.numbers_with_estimate(host, index, timings),
                (Some(view), None) => view.numbers(host, index),
                (None, Some(timings)) => {
                    ledger.waiting_numbers_with_estimate(&id, input.holders, timings)
                }
                (None, None) => ledger.waiting_numbers(&id, input.holders),
            };
            let ledger_reason = input.pool.map_or_else(
                || ledger.waiting_reason(&id),
                |pool| pool.waiting_reason(host, &id),
            );
            let service = crate::model::service_waiting_reason(
                input.service_waits,
                &id,
                ledger_reason.as_deref(),
                input.pool.map(|pool| (pool, host)),
            );
            let numbers = numbers.filter(|_| service != Some(crate::pool_service::SUCCESSOR_WAIT));
            let why = service.map(str::to_owned).or_else(|| {
                numbers
                    .as_ref()
                    .map(wrq_core::waiting_sentence)
                    .or_else(|| pool_view.and_then(|view| view.no_host_reason(index)))
                    .or_else(|| ledger_reason.clone())
            });
            let reason = service.map(str::to_owned).or(ledger_reason);
            let short = why.as_deref().map(crate::client_waiting::short);
            let mut record = json!({"id":id, "waiting_for":reason, "numbers":numbers, "why":why});
            if let Some(short) = short {
                record["short"] = json!(short);
            }
            if let Some(split) = crate::model::queued_memory_split(input.ledger, input.pool, &id) {
                record["memory_split"] = json!(split);
            }
            record
        })
        .collect();
    let disk: Vec<_> = ledger.disk().iter().map(|space| {
        let floor = config.disk.floor_bytes(space.total_bytes);
        json!({"filesystem":space.filesystem, "free_bytes":space.free_bytes, "total_bytes":space.total_bytes, "floor_bytes":floor, "short":config.disk.short(space)})
    }).collect();
    let source = ledger
        .topology()
        .map_or(wrq_core::CpuTopologySource::Unknown, |topology| {
            topology.source
        });
    let known = ledger
        .topology()
        .filter(|_| source != wrq_core::CpuTopologySource::Unknown);
    let ids: std::collections::BTreeSet<_> = config
        .home(wrq_core::Side::Tla)
        .iter()
        .chain(config.home(wrq_core::Side::General))
        .copied()
        .chain(
            known
                .into_iter()
                .flat_map(|topology| topology.cpus.iter().map(|cpu| cpu.id)),
        )
        .collect();
    let topology: Vec<_> = ids.into_iter().map(|id| {
        let cpu = known.and_then(|topology| topology.cpus.iter().find(|cpu| cpu.id == id));
        json!({"id":id, "kind":cpu.map_or("unknown", |cpu| match cpu.kind { wrq_core::CpuKind::Performance => "performance", wrq_core::CpuKind::Efficiency => "efficiency" }), "core_id":cpu.map(|cpu| cpu.core_id), "siblings":cpu.map(|cpu| cpu.siblings.as_slice()).unwrap_or_default()})
    }).collect();
    let now = crate::service::now();
    let lent_ids = ledger.lent_pool_ids();
    let running: Vec<_> = ledger.running().iter().map(public_admission).collect();
    let frozen: Vec<_> = ledger.frozen().map(public_admission).collect();
    let mut record = json!({"host":host, "topology_source":source, "topology":topology, "disk":disk, "tests_pool":tests_pool(ledger, now), "tla_cpus":config.home(wrq_core::Side::Tla), "general_cpus":config.home(wrq_core::Side::General),
        "cpus":cpus, "free_cpus":config.home(wrq_core::Side::Tla).iter().chain(config.home(wrq_core::Side::General)).filter(|cpu| !busy.contains(cpu) && !lent_ids.contains(cpu) && !config.tests_pool().is_some_and(|pool| pool.cpus.contains(cpu))).collect::<Vec<_>>(),
        "free_memory_mib":config.usable_memory_mib().saturating_sub(held), "usable_memory_mib":config.usable_memory_mib(), "state":input.pool.map_or(Some("up"), |pool| pool.host_state(host).map(wrq_core::HostState::name)), "running":running, "frozen":frozen, "waiting":waiting});
    let forge_status: std::collections::BTreeMap<_, _> = config
        .forges
        .iter()
        .filter_map(|(name, forge)| match forge {
            wrq_core::ForgeConfig::Github(_) => Some((name, "github: active")),
            wrq_core::ForgeConfig::Gitlab(_) => Some((name, "gitlab: active")),
            wrq_core::ForgeConfig::Gitea(_) => Some((name, "gitea: active")),
            wrq_core::ForgeConfig::Forgejo(_) => None,
        })
        .collect();
    if !forge_status.is_empty() {
        record["forge_status"] = json!(forge_status);
    }
    record["cpu_pressure"] = json!(ledger.cpu_pressure);
    record["log_reserve_mib"] = json!(ledger.held_log_reserve_mib());
    if let Some(sizes) = &ledger.state_volume {
        record["state_volume"] = json!(sizes);
    }
    if let Some(report) = &ledger.image_report {
        record["image_report"] = json!(report);
    }
    if !lent_ids.is_empty() {
        record["lent_pool"] = lent_pool(ledger, now, &lent_ids);
    }
    if let Some(writes) = disk_writes_view(&config.disk, ledger.disk_writes(crate::service::now()))
    {
        record["disk_writes"] = writes;
    }
    if let Some(host) = input.pool.and_then(|pool| pool.hosts.get(host)) {
        record["platform"] = json!(host.platform);
        record["kinds"] = json!(host.kinds);
        record["available"] = json!(host.available);
        record["load"] = json!(host.load());
    }
    record
}

pub(crate) fn history(
    state: &State,
    host: &str,
    query: &std::collections::BTreeMap<String, String>,
    from: u64,
    to: u64,
    (offset, limit): (usize, usize),
) -> Result<Value> {
    let records = state
        .jobs
        .values()
        .filter(|job| job.phase == Phase::Ended)
        .filter(|job| {
            let time = job
                .ended_ms
                .or_else(|| job.attempt.as_ref().and_then(|attempt| attempt.ended_ms))
                .unwrap_or(job.submitted_ms);
            time >= from && time <= to
        })
        .map(|job| job_record_for_history(state, job, host))
        .collect::<Result<Vec<_>>>()?;
    let mut records = matching(records, query);
    // Newest first, the id breaking a tie, so that a page is the same page on every read.
    records.sort_by(|a, b| {
        let key = |record: &Value| {
            (
                record["ended_ms"].as_u64().unwrap_or(0),
                record["id"].as_str().map(str::to_owned),
            )
        };
        key(b).cmp(&key(a))
    });
    let total = records.len();
    let jobs: Vec<Value> = records.into_iter().skip(offset).take(limit).collect();
    Ok(json!({"total":total, "jobs":jobs}))
}

/// What a TLA or Quint check that passed was expected to find, in words: `None` when it expected a clean pass,
/// or did not pass. A Quint job names the property its job file declared (`must_fail`), not the generated checker
/// property (`q_inv_<name>`) the expectation holds.
pub(crate) fn expected_text(job: &Job, quint: Option<&wrq_core::QuintJob>) -> Option<String> {
    match (&job.outcome, &job.expectation) {
        (Some(wrq_runner::Outcome::Passed), Some(wrq_core::Expectation::Fail(property))) => {
            let property = quint
                .and_then(|declaration| declaration.must_fail.as_deref())
                .unwrap_or(property);
            Some(if property == "deadlock" {
                "a deadlock is reached".to_owned()
            } else {
                format!("{property} is violated")
            })
        }
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn filter_records(
    records: Vec<Value>,
    query: &std::collections::BTreeMap<String, String>,
) -> Value {
    Value::Array(matching(records, query))
}

fn matching(records: Vec<Value>, query: &std::collections::BTreeMap<String, String>) -> Vec<Value> {
    records
        .into_iter()
        .filter(|record| {
            [
                ("project", &record["source"]["project"]),
                ("worktree", &record["source"]["worktree"]),
                ("kind", &record["kind"]),
                ("outcome", &record["outcome"]),
            ]
            .into_iter()
            .all(|(key, value)| {
                query
                    .get(key)
                    .is_none_or(|filter| value.as_str() == Some(filter.as_str()))
            })
        })
        .collect()
}

fn job_record_for_history(state: &State, item: &Job, host: &str) -> Result<Value> {
    let mut value = job(state, item, host, false)?;
    value["peak_mem_gib"] = json!(item
        .attempt
        .as_ref()
        .map_or(0.0, |attempt| gib(attempt.usage.peak_memory)));
    Ok(value)
}

/// The job's phase, except that a frozen or held job says so.
fn job_state(job: &Job) -> &'static str {
    match job.reported_phase() {
        Phase::Running if job.frozen => "frozen",
        Phase::Queued if job.held.is_some() => "held",
        other => phase(other),
    }
}

fn phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "queued",
        Phase::Running => "running",
        Phase::Stopping => "stopping",
        Phase::Paused => "paused",
        Phase::Ended => "ended",
    }
}

/// An outcome's name as the API and `wrq tla runs` show it: `passed`, `timeout`, `error`, ...
pub fn outcome(outcome: &wrq_runner::Outcome) -> &'static str {
    use wrq_runner::Outcome;
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Unexpected => "unexpected",
        Outcome::Failed(_) => "failed",
        Outcome::Oom => "oom",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::Paused(_) => "paused",
        Outcome::Error(_) => "error",
    }
}

/// An outcome's name where a pause and a stop at the cap are counted apart (`wrq tla runs
/// --outcome`, the stats answer and its `outcome` filter): `at_cap` for a cap stop, else the
/// name `outcome` gives. The job record keeps `paused` for both, with the kind in `pause`.
pub fn outcome_counted(outcome: &wrq_runner::Outcome) -> &'static str {
    match outcome {
        wrq_runner::Outcome::Paused(pause) if pause.kind == PauseKind::Cap => "at_cap",
        other => self::outcome(other),
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display units do not require byte precision"
)]
pub(crate) fn gib(bytes: u64) -> f64 {
    bytes as f64 / 1_073_741_824.0
}
