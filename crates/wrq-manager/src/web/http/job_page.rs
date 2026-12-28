//! Builds bounded job-list pages and attaches figures to snapshot records.
//! The cursor tracks the original order, including display-truncated rows.
use super::{
    job_routes::{add_build_log_presence, open_log, scan_view_log},
    response::fault,
    route::PageAnswer,
    ContextData,
};
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

/// `GET /api/v1/jobs` defaults to a bounded page; its array continuation is in `X-Wrq-Next-Before`.
pub(crate) fn page_jobs(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    query: &BTreeMap<String, String>,
) -> Result<PageAnswer> {
    let read_snapshot = context.ended_reader.open_snapshot()?;
    page_jobs_in_snapshot(context, snapshot, read_snapshot.as_ref(), query)
}

pub(crate) fn page_jobs_in_snapshot(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    read_snapshot: &dyn crate::storage::EndedJobSnapshot,
    query: &BTreeMap<String, String>,
) -> Result<PageAnswer> {
    let all = query.get("all").is_some_and(|all| all == "1");
    let (limit, before) = if all {
        (usize::MAX - 1, None)
    } else {
        let limit = query.get("limit").map_or(Ok(200), |limit| {
            limit
                .parse::<usize>()
                .map_err(|_error| fault(400, "invalid limit"))
        })?;
        if limit == 0 {
            return Err(fault(400, "limit must be positive"));
        }
        (limit.min(200), query.get("before").map(String::as_str))
    };
    let mut jobs = read_snapshot
        .list_rows(
            snapshot,
            crate::ended_list::Filter::Page(query),
            before,
            limit + 1,
        )?
        .ok_or_else(|| fault(400, "unknown job cursor"))?;
    let limit = if all {
        // The unbounded variant predates pagination and has always used ID order.
        jobs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        limit
    } else if before.is_none() {
        limit.min(jobs.iter().take_while(|job| !job.ended()).count() + 100)
    } else {
        limit
    };
    #[cfg(not(test))]
    let now = crate::service::now();
    #[cfg(test)]
    let now = context
        .page_now
        .lock()
        .unwrap()
        .unwrap_or_else(crate::service::now);
    let mut records = Vec::new();
    let mut bytes = 2;
    let mut next = None;
    let pending_state = std::cell::OnceCell::new();
    for (index, job) in jobs.iter().enumerate().take(limit) {
        let projected;
        let compact = if job.pending {
            let state = pending_state.get_or_init(|| snapshot.page_state());
            projected = crate::jobs::compact_list(
                state,
                job.job.as_deref().context("missing pending job")?,
                &snapshot.host,
            )?;
            &projected
        } else if job.job.is_some() {
            snapshot
                .jobs
                .get(&job.id)
                .context("job absent from snapshot")?
                .as_ref()
                .as_ref()
                .map_err(|error| anyhow::anyhow!(error.clone()))?
        } else {
            projected = read_snapshot.read_page_job(snapshot, &job.id, now)?;
            &projected
        };
        let mut record = snapshot_record(context, snapshot, compact, now, false)?;
        if all {
            records.push(record);
            continue;
        }
        if let Some(fields) = record.as_object_mut() {
            for field in ["platforms", "cache_id"] {
                fields.remove(field);
            }
            let mut truncated = false;
            for (key, value) in fields.iter_mut() {
                if key != "id" && key != "state" {
                    truncated |= truncate_page_text(value);
                }
            }
            if truncated {
                fields.insert("truncated".into(), serde_json::Value::Bool(true));
            }
        }
        let size = serde_json::to_vec(&record)?.len() + usize::from(!records.is_empty());
        if bytes + size >= 200_000 {
            break;
        }
        bytes += size;
        records.push(record);
        if index + 1 < jobs.len() {
            next = Some(job.id.clone());
        } else {
            next = None;
        }
    }
    Ok((
        serde_json::Value::Array(records),
        next,
        (!all).then(|| snapshot.age_ms()),
    ))
}

/// Maximum UTF-8 bytes per display string in a page row, including the ellipsis.
const PAGE_TEXT_MAX: usize = 512;
/// Maximum number of entries in any page-row array or map.
const PAGE_COLLECTION_MAX: usize = 64;

pub(crate) fn truncate_page_text(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) if text.len() > PAGE_TEXT_MAX => {
            let mut end = PAGE_TEXT_MAX - '…'.len_utf8();
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
            true
        }
        serde_json::Value::Array(values) => {
            let mut changed = values.len() > PAGE_COLLECTION_MAX;
            values.truncate(PAGE_COLLECTION_MAX);
            for value in values {
                changed |= truncate_page_text(value);
            }
            changed
        }
        serde_json::Value::Object(values) => {
            let mut changed = values.len() > PAGE_COLLECTION_MAX;
            if changed {
                let keys: Vec<_> = values.keys().skip(PAGE_COLLECTION_MAX).cloned().collect();
                for key in keys {
                    values.remove(&key);
                }
            }
            for value in values.values_mut() {
                changed |= truncate_page_text(value);
            }
            changed
        }
        _ => false,
    }
}

#[cfg(test)]
pub(super) fn snapshot_jobs(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    query: &BTreeMap<String, String>,
    now: u64,
) -> Result<serde_json::Value> {
    let records = snapshot
        .jobs
        .values()
        .map(|view| {
            let compact = view
                .as_ref()
                .as_ref()
                .map_err(|error| anyhow::anyhow!(error.clone()))?;
            snapshot_record(context, snapshot, compact, now, false)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::http_views::filter_records(records, query))
}

pub(super) fn add_resource_figures(
    context: &ContextData,
    value: &mut serde_json::Value,
    input: &crate::http_figures::Input,
    now: u64,
) {
    attach_resource_figures(
        context.figures_store.as_ref(),
        &context.figures_error_logged,
        value,
        input,
        now,
    );
}

pub(crate) fn attach_resource_figures(
    store: Option<&Mutex<crate::sample_store::SqliteSampleStore>>,
    logged: &AtomicBool,
    value: &mut serde_json::Value,
    input: &crate::http_figures::Input,
    now: u64,
) {
    let result = store.map(|store| {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::http_figures::query(&*store, input, now)
    });
    match result {
        Some(Ok(figures)) => value["resource_figures"] = figures,
        result => {
            if let Some(Err(error)) = result {
                if !logged.swap(true, Ordering::Relaxed) {
                    eprintln!("wrq: job resource figures unavailable: {error:#}");
                }
            }
            value["resource_figures"] = serde_json::Value::Null;
            value["resource_figures_unavailable"] = serde_json::json!("metric store unavailable");
        }
    }
}

pub(crate) fn add_usage_profile<'a>(
    store: Option<&Mutex<crate::sample_store::SqliteSampleStore>>,
    value: &mut serde_json::Value,
    job: &crate::Job,
    jobs: impl Iterator<Item = &'a crate::Job>,
    history: &wrq_core::AdmitByHistory,
    now: u64,
) {
    let result = store.map(|store| {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::http_usage_profile::query(&*store, job, jobs, history, now)
    });
    match result {
        Some(Ok(profile)) => value["usage_profile"] = profile,
        _ => {
            value["usage_profile"] = serde_json::Value::Null;
            value["usage_profile_unavailable"] = serde_json::json!("metric store unavailable");
        }
    }
}

pub(super) fn snapshot_record(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    compact: &crate::http_views::CommonListRecord,
    now: u64,
    detail: bool,
) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(compact)?;
    crate::http_views::hide_build_wait(&mut value, &snapshot.service_waits, &compact.id);
    crate::http_views::set_forge_name(
        &mut value,
        snapshot
            .forge_names
            .visible(compact.recorded_forge_name.as_deref(), detail),
    );
    if detail {
        value
            .as_object_mut()
            .expect("compact is an object")
            .remove("cpu_series");
        add_build_log_presence(context, &compact.id, &mut value);
        if let Some(job) = snapshot.client_jobs.iter().find(|job| job.id == compact.id) {
            if job.phase == wrq_runner::Phase::Queued {
                if let Some(reason) = snapshot.queued_progress(job).waiting_for {
                    value["waiting_for"] = serde_json::json!(reason);
                }
            }
            let ledger = snapshot
                .pool
                .as_ref()
                .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
                .map_or(&snapshot.ledger, |host| &host.ledger);
            crate::http_views::add_lent_placement(&mut value, job, ledger);
            add_usage_profile(
                context.figures_store.as_ref(),
                &mut value,
                job,
                snapshot.client_jobs.iter().map(AsRef::as_ref),
                &ledger.config().admit_by_history,
                now,
            );
        }
        if let Some(detail) = &compact.detail {
            add_resource_figures(context, &mut value, &detail.figures, now);
        }
        if let Some(fields) = compact
            .detail
            .as_ref()
            .and_then(|detail| detail.value.as_object())
        {
            value
                .as_object_mut()
                .expect("compact is an object")
                .extend(fields.clone());
        }
        value["last_output_s_ago"] = serde_json::json!(compact
            .detail
            .as_ref()
            .and_then(|detail| detail.last_output_ms)
            .map(|time| now.saturating_sub(time) / 1000));
    }
    crate::live_readings::snapshot_page(
        context.live_runner.get().map(Arc::as_ref),
        snapshot,
        &compact.id,
        detail,
        &mut value,
    );
    let (elapsed, position, host) = crate::jobs::list_dynamic(snapshot, compact, now);
    let (memory, cpus, workers, cap, mut pause, note) =
        crate::jobs::list_config_figures(snapshot, compact);
    if let (Some((prior, last)), Some(tla)) = (compact.cap_running, pause.get_mut("tla")) {
        let elapsed_ms = compact
            .attempt_times
            .map_or(0, |(start, end)| end.unwrap_or(now).saturating_sub(start));
        tla["running_s"] = serde_json::json!(prior.saturating_add(elapsed_ms).max(last) / 1000);
    }
    value["elapsed_s"] = serde_json::json!(elapsed);
    value["position"] = serde_json::json!(position);
    value["host"] = serde_json::json!(host);
    value["queued_s_ago"] =
        serde_json::json!(now.saturating_sub(value["submitted_ms"].as_u64().unwrap_or(0)) / 1000);
    value["stopping_s"] = serde_json::json!(compact
        .stopping_ms
        .map(|since| now.saturating_sub(since) / 1000));
    value["mem_gib"] = serde_json::json!(memory);
    value["cpus"] = serde_json::json!(cpus);
    if detail && value["admitted_cpus"].is_null() {
        value["declared_cpus"] = serde_json::json!(cpus);
    }
    if let Some(workers) = workers {
        value["workers"] = serde_json::json!(workers);
    }
    value["cap_s"] = serde_json::json!(cap);
    if let Some(enforced) = compact
        .observed_cap_s
        .filter(|&enforced| cap.is_some_and(|size| size != enforced))
    {
        value["enforced_cap_s"] = serde_json::json!(enforced);
    } else if let Some(object) = value.as_object_mut() {
        object.remove("enforced_cap_s");
    }
    value["pause"] = pause;
    value["memory_note"] = serde_json::json!(note);
    if detail {
        if let Some(tla) = value.get_mut("tla") {
            if let Some((prior, last)) = compact.cap_running {
                let elapsed_ms = compact
                    .attempt_times
                    .map_or(0, |(start, end)| end.unwrap_or(now).saturating_sub(start));
                tla["running_s"] =
                    serde_json::json!(prior.saturating_add(elapsed_ms).max(last) / 1000);
            }
            tla["cap_s"] = serde_json::json!(compact
                .detail
                .as_ref()
                .and_then(|detail| detail.timeout_secs)
                .or(cap));
        }
    }
    if let Some((number, has_attempt)) = compact.log {
        let id = if number == 0 {
            compact.id.clone()
        } else {
            format!("{}-{number}", compact.id)
        };
        scan_view_log(&mut value, open_log(context, &id, has_attempt));
    }
    Ok(value)
}
