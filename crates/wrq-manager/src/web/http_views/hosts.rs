//! Renders host resources and pool placement.
//! The view reports only the public admission and usage facts.
use super::detail::disk_writes_view;
use serde_json::{json, Value};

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
