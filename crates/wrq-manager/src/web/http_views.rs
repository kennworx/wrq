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
use wrq_core::{JobFile, JobId, JobKind, Size, UnixMillis};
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
    #[serde(with = "wrq_core::utc_text")]
    pub(crate) submitted_at: UnixMillis,
    #[serde(default, rename = "ended_at", with = "wrq_core::utc_millis::optional")]
    ended_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_tree_sha256: Option<String>,
    #[serde(flatten)]
    pub(crate) model: Option<ModelListFields>,
    #[serde(skip)]
    pub(crate) attempt_times: Option<(UnixMillis, Option<UnixMillis>)>,
    #[serde(skip)]
    pub(crate) unstarted_container_memory: Option<u64>,
    #[serde(skip)]
    pub(crate) selected_host: Option<String>,
    #[serde(skip)]
    pub(crate) display_host: Option<String>,
    #[serde(skip)]
    pub(crate) model_config: Option<crate::jobs::ModelConfig>,
    #[serde(skip)]
    pub(crate) stopping_at: Option<UnixMillis>,
    #[serde(skip)]
    pub(crate) cap_running: Option<(std::time::Duration, std::time::Duration)>,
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
    pub(crate) last_output_at: Option<UnixMillis>,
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
    let mut value = job_fields_at(state, job, host, detail, UnixMillis::from_millis(now))?;
    hide_build_wait(&mut value, &state.service_waits, &job.id);
    Ok(value)
}

// Keep the build observation in cached fields; the service fence belongs to the snapshot.
pub(crate) fn job_fields_at(
    state: &State,
    job: &Job,
    host: &str,
    detail: bool,
    now: UnixMillis,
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
    let elapsed = job.active_timestamps().map_or(0, |(start, end)| {
        end.unwrap_or(now)
            .saturating_duration_since(start)
            .as_secs()
    });
    let mut value = json!({
        "id":job.id, "name":job.name, "kind":kind.as_str(), "state":job_state(job), "hold":job.held, "pause_requested":job.pause_requested,
        "stopping_s":job.stopping_ms.filter(|_| job.phase == Phase::Stopping).map(|since| now.saturating_duration_since(UnixMillis::from_millis(since)).as_secs()),
        "pause":Value::Null, "outcome":job.outcome.as_ref().map(outcome), "priority":job.priority.or_else(|| priority.and_then(|priority| i32::try_from(priority).ok())).unwrap_or(job_kind.default_priority()),
        "source":job.source, "forgejo":job.forgejo.as_ref().map(forge_view), "host":attempt.map_or(job.host.as_deref().unwrap_or(host), |attempt| &attempt.host), "cpus":cpus, "platforms":job.platforms,
        "cpu_ids":job.cpu_ids, "pool_size":job.admitted.as_ref().and_then(|admitted| admitted.pool_size), "mem_gib":memory_gib, "memory_note":note, "queued_s_ago":now.saturating_duration_since(UnixMillis::from_millis(job.submitted_ms)).as_secs(),
        "elapsed_s":elapsed, "cap_s":cap_s, "position":position, "lines":0, "live":job.phase != Phase::Ended,
        "container_count":attempt.and_then(|attempt| attempt.usage.container_count),
        "exit_code":match job.outcome { Some(wrq_runner::Outcome::Failed(code)) => Some(code), _ => None },
        "expected":expected_text(job, quint),
        "note":job_note(job, load_freeze_note(state, job, now.as_millis()).as_deref()), "submitted_at":UnixMillis::from_millis(job.submitted_ms).to_utc_text(), "ended_at":job.ended_ms.or_else(|| attempt.and_then(|attempt| attempt.ended_ms)).map(UnixMillis::from_millis).and_then(UnixMillis::to_utc_text),
    });
    add_live_cpu_view(&mut value, job, detail, now.as_millis());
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
        t: UnixMillis::from_millis(timestamp_ms)
            .saturating_duration_since(UnixMillis::from_millis(attempt.started_ms))
            .as_secs(),
        cpu: cpu(cpu_millis),
    }
}

/// Why a paused job is paused: its kind and text, and for a stop at the cap the facts the owner decides by.
fn pause_value(job: &Job, cap_s: Option<u64>, now: UnixMillis) -> Option<(Value, [String; 4])> {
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

mod detail;
#[cfg(test)]
pub(crate) use detail::disk_writes_view;
use detail::{cap_facts, job_detail, tla_panel};
pub(crate) use detail::{cpu, quint_size, tla_size};
mod hosts;
#[cfg(test)]
pub(crate) use hosts::host;
pub(crate) use hosts::host_with_view;
mod history;
#[cfg(test)]
pub(crate) use history::filter_records;
use history::job_state;
pub(crate) use history::{expected_text, gib, history};
pub use history::{outcome, outcome_counted};
