//! Windowed metric-store figures for the Stats API.
use crate::sample_store::{AllocationRecord, SampleStore, SqliteSampleStore};
use anyhow::Context;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
struct Gauge {
    mean: f64,
    max: f64,
}

fn gauge(values: impl Iterator<Item = f64>) -> Option<Gauge> {
    let (sum, count, max) = values.fold(
        (0.0, 0_u32, f64::NEG_INFINITY),
        |(sum, count, max), value| (sum + value, count + 1, max.max(value)),
    );
    (count > 0).then(|| Gauge {
        mean: sum / f64::from(count),
        max,
    })
}

fn utc(millis: i64) -> anyhow::Result<String> {
    wrq_core::format_utc_millis(millis).context("metric timestamp is outside the UTC text range")
}

#[expect(
    clippy::cast_precision_loss,
    reason = "metric figures are approximate gauges"
)]
fn allocation(rows: &[AllocationRecord]) -> anyhow::Result<Option<serde_json::Value>> {
    let Some((first, last)) = rows.first().zip(rows.last()) else {
        return Ok(None);
    };
    let since = utc(i64::try_from(first.ts_ms)?)?;
    let delta = |first: u64, last: u64| if last < first { last } else { last - first };
    Ok(Some(serde_json::json!({
        "host": first.host_name, "scope": first.scope, "since": since,
        "used_cpu_millis": gauge(rows.iter().map(|r| r.figures.used_cpu_millis as f64)),
        "used_memory": gauge(rows.iter().map(|r| r.figures.used_memory as f64)),
        "declared_cpus": gauge(rows.iter().map(|r| r.figures.declared_cpus as f64)),
        "declared_memory_mib": gauge(rows.iter().map(|r| r.figures.declared_memory_mib as f64)),
        "ratio": gauge(rows.iter().filter_map(|r| r.figures.ratio)),
        "cpu_waiting": gauge(rows.iter().filter_map(|r| r.cpu_waiting.map(|v| v as f64))),
        "memory_waiting": gauge(rows.iter().filter_map(|r| r.memory_waiting.map(|v| v as f64))),
        "reclaims": delta(first.figures.reclaims, last.figures.reclaims),
        "failed_reclaims": delta(first.figures.failed_reclaims, last.figures.failed_reclaims),
        "brake_held_ms": delta(first.figures.brake_held_ms, last.figures.brake_held_ms),
        "brake_held_admissions": delta(first.figures.brake_held_admissions, last.figures.brake_held_admissions),
        "overbooked_ms": delta(first.figures.overbooked_ms, last.figures.overbooked_ms),
        "overbooked_admissions": delta(first.figures.overbooked_admissions, last.figures.overbooked_admissions),
        "freezes": delta(first.figures.freezes, last.figures.freezes),
        "frozen_usec": delta(first.figures.frozen_usec, last.figures.frozen_usec)
    })))
}

#[expect(
    clippy::indexing_slicing,
    reason = "stats constructs the totals object"
)]
pub(crate) fn apply(
    store: &SqliteSampleStore,
    result: &mut serde_json::Value,
    from: u64,
    now: u64,
) -> anyhow::Result<()> {
    let from = i64::try_from(from).unwrap_or(i64::MAX);
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let (totals, pool_totals, (samples_since, allocations_since), sample_hosts, records) = store
        .read_snapshot(|store| {
            Ok((
                store.window_totals(from, now)?,
                store.grouped_window_totals(from, now, true)?,
                store.oldest_metrics()?,
                store.sample_host_starts(from, now)?,
                store.read_allocations(from, now)?,
            ))
        })?;
    let sample_hosts: Vec<_> = sample_hosts
        .into_iter()
        .map(|(host, since_ms)| {
            utc(since_ms).map(|since| serde_json::json!({ "host": host, "since": since }))
        })
        .collect::<anyhow::Result<_>>()?;
    let mut groups = BTreeMap::<(String, String), Vec<AllocationRecord>>::new();
    for record in records {
        groups
            .entry((record.host_name.clone(), record.scope.clone()))
            .or_default()
            .push(record);
    }
    let allocations: Vec<_> = groups
        .values()
        .filter_map(|rows| allocation(rows).transpose())
        .collect::<anyhow::Result<_>>()?;
    result["totals"]["used_cpu_h"] =
        serde_json::json!(totals.iter().map(|t| t.cpu_hours).sum::<f64>());
    let host_totals: Vec<_> = totals
        .iter()
        .map(|total| {
            serde_json::json!({
                "host": total.host,
                "cpu_hours": total.cpu_hours,
                "memory_gib_hours": total.memory_gib_hours,
                "throttled_seconds": (!total.throttled_incomplete).then_some(total.throttled_seconds),
            })
        })
        .collect();
    let pool_totals: Vec<_> = pool_totals
        .into_iter()
        .map(|total| {
            let since = utc(total.since_ms)?;
            Ok(serde_json::json!({
                "host": total.host,
                "pool": total.pool,
                "since": since,
                "cpu_hours": total.cpu_hours,
                "memory_gib_hours": total.memory_gib_hours,
                "throttled_seconds": (!total.throttled_incomplete).then_some(total.throttled_seconds),
            }))
        })
        .collect::<anyhow::Result<_>>()?;
    let sampled_memory = (!totals.is_empty()).then(|| {
        totals
            .iter()
            .map(|total| total.memory_gib_hours)
            .sum::<f64>()
    });
    result["metrics"] = serde_json::json!({
        "host_totals": host_totals,
        "pool_totals": pool_totals,
        "sampled_memory_gib_h": sampled_memory,
        "samples_since": samples_since.map(utc).transpose()?,
        "sample_hosts": sample_hosts,
        "allocations_since": allocations_since.map(utc).transpose()?,
        "throttled_seconds": totals.iter().all(|t| !t.throttled_incomplete)
            .then(|| totals.iter().map(|t| t.throttled_seconds).sum::<f64>()),
        "allocations": allocations,
    });
    Ok(())
}
