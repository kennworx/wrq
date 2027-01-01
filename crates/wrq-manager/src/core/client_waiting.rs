//! Bounded client waiting records built once for a published queue snapshot.
use std::collections::BTreeMap;

pub(super) fn bounded(text: &str) -> String {
    let mut end = text.len().min(512);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end)
        .expect("end is a character boundary")
        .to_owned()
}

pub(crate) fn short(full: &str) -> String {
    let mut clauses = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (offset, ch) in full.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ';' if depth == 0
                && full
                    .get(offset..)
                    .is_some_and(|tail| tail.starts_with("; ")) =>
            {
                clauses.push(full.get(start..offset).expect("character boundaries"));
                start = offset + 2;
            }
            _ => {}
        }
    }
    clauses.push(full.get(start..).expect("character boundary"));
    let parts: Vec<_> = clauses
        .into_iter()
        .filter(|part| {
            part.starts_with("needs ")
                || part.starts_with("reserving: ")
                || *part == "lent pool: CPU kind not eligible"
                || (part.starts_with("memory ") && part.contains(" MiB tmpfs)"))
                || part.contains(" free of ")
                || part.starts_with("the first ends ")
                || part.starts_with("the first is past its typical end ")
                || part.starts_with("expected start ")
                || part.starts_with("— ")
                || part.starts_with("queue held ")
        })
        .collect();
    if parts.is_empty() {
        bounded(full)
    } else {
        bounded(&parts.join("; "))
    }
}

const HOST_LIMIT: usize = 8;
pub(crate) const RESPONSE_LIMIT: usize = 1_000_000;

pub(crate) fn hosts_omitted(
    pool: Option<&wrq_core::Pool>,
    records: &[crate::ClientWaiting],
) -> bool {
    records.len() == HOST_LIMIT && pool.is_some_and(|pool| pool.hosts.len() > HOST_LIMIT)
}

/// Attach whole explanations while keeping the reply within its waiting-detail byte budget.
pub(crate) fn attach(
    response: &mut crate::Response,
    records: &BTreeMap<String, Vec<crate::ClientWaiting>>,
    pool: Option<&wrq_core::Pool>,
    mut remaining: usize,
) -> anyhow::Result<()> {
    for job in &mut response.jobs {
        if job.phase != wrq_runner::Phase::Queued {
            continue;
        }
        if let Some(waiting) = records.get(&job.id) {
            let cost = serde_json::to_vec(waiting)?.len() + 48;
            if cost < remaining {
                job.waiting = Some(waiting.clone());
                job.waiting_truncated = hosts_omitted(pool, waiting);
                remaining -= cost;
            } else {
                job.waiting_truncated = true;
            }
        }
    }
    Ok(())
}

pub(crate) fn head_waiting(
    id: &wrq_core::JobId,
    records: &BTreeMap<String, Vec<crate::ClientWaiting>>,
) -> Option<String> {
    use std::fmt::Write as _;
    let mut text = String::new();
    for entry in records.get(&id.to_string())? {
        writeln!(text, "#1 {id} on {}: {}", entry.host, entry.full).expect("writing to a string");
    }
    Some(text.trim_end_matches('\n').to_owned())
}

pub(crate) fn capture(
    state: &crate::State,
    host: &str,
    drain: &Result<crate::drain_view::DrainSnapshot, String>,
    now: u64,
) -> BTreeMap<String, Vec<crate::ClientWaiting>> {
    let waiting = state.waiting_ids();
    if waiting.is_empty() {
        return BTreeMap::new();
    }
    let timings = drain
        .as_ref()
        .ok()
        .map(|d| {
            d.estimate_timings(
                wrq_core::UnixMillis::from_millis(now),
                &state.duration_history,
            )
        })
        .unwrap_or_default();
    let holders: Vec<_> = timings
        .iter()
        .filter_map(|timing| {
            Some(wrq_core::HolderInfo {
                id: timing.id.clone(),
                cap_secs: timing.cap_secs?,
                elapsed_secs: timing.elapsed_secs,
            })
        })
        .collect();
    let pool_view = state.pool.as_ref().map(|pool| pool.waiting_view(&holders));
    let hosts: Vec<&str> = state.pool.as_ref().map_or_else(
        || vec![host],
        |pool| {
            pool.hosts
                .keys()
                .take(HOST_LIMIT)
                .map(String::as_str)
                .collect()
        },
    );
    let mut records = BTreeMap::new();
    for (index, id) in waiting.iter().enumerate() {
        let key = id.to_string();
        let job = state.jobs.get(&key);
        let assigned = job.and_then(crate::Job::image_host);
        let entries = assigned
            .as_ref()
            .map_or(hosts.as_slice(), std::slice::from_ref)
            .iter()
            .map(|host| {
                let mut numbers = pool_view.as_ref().map_or_else(
                    || {
                        state
                            .ledger
                            .waiting_numbers_with_estimate(id, &holders, &timings)
                    },
                    |view| view.numbers_with_estimate(host, index, &timings),
                );
                let service = state.service_waits.get(id).and_then(|reason| {
                    if reason == crate::pool_service::SUCCESSOR_WAIT {
                        let held = state.queue_hold().is_some()
                            || job.is_some_and(|job| job.held.is_some());
                        return (!held).then_some(reason.as_str());
                    }
                    let ledger_reason = state.pool.as_ref().map_or_else(
                        || state.ledger.waiting_reason(id),
                        |pool| pool.waiting_reason(host, id),
                    );
                    crate::model::service_waiting_reason(
                        &state.service_waits,
                        id,
                        ledger_reason.as_deref(),
                        state.pool.as_ref().map(|pool| (pool, *host)),
                    )
                });
                if service == Some(crate::pool_service::SUCCESSOR_WAIT) {
                    numbers = None;
                }
                let log_wait = pool_view.as_ref().map_or_else(
                    || state.ledger.log_reserve_wait(id),
                    |view| view.log_reserve_wait(host, id),
                );
                if let Some(numbers) = numbers.as_mut().filter(|_| log_wait.is_some()) {
                    numbers.estimate = None;
                }
                let override_reason = service.map(str::to_owned).or(log_wait);
                let has_room = override_reason.is_none()
                    && numbers
                        .as_ref()
                        .is_some_and(wrq_core::WaitingNumbers::sentence_has_room);
                let full = override_reason
                    .or_else(|| numbers.as_ref().map(wrq_core::waiting_sentence))
                    .or_else(|| {
                        pool_view
                            .as_ref()
                            .and_then(|view| view.no_host_reason(index))
                    })
                    .or_else(|| {
                        state
                            .pool
                            .as_ref()
                            .and_then(|pool| pool.waiting_reason(host, id))
                    })
                    .unwrap_or_else(|| "— waiting reason unavailable".to_owned());
                // Keep the whole accounting sentence: the last pool can contain the blocker.
                let short = short(&full);
                let full_len = full.len();
                let full = if has_room { full } else { bounded(&full) };
                let mut truncated = host.len() > 512 || full.len() < full_len;
                if let Some(numbers) = &mut numbers {
                    if let Some(hold) = &mut numbers.hold {
                        truncated |= hold.reason.len() > 512;
                        hold.reason = bounded(&hold.reason);
                    }
                    if let Some(estimate) = &mut numbers.estimate {
                        match &mut estimate.result {
                            wrq_core::StartEstimate::Available { source, .. } => {
                                truncated |= source.len() > 512;
                                *source = bounded(source);
                            }
                            wrq_core::StartEstimate::Unavailable { reason } => {
                                truncated |= reason.len() > 512;
                                *reason = bounded(reason);
                            }
                            wrq_core::StartEstimate::Now => {}
                        }
                    }
                }
                crate::ClientWaiting {
                    host: bounded(host),
                    short,
                    full,
                    numbers,
                    truncated,
                }
            })
            .collect();
        records.insert(key, entries);
    }
    records
}
