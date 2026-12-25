//! Compact host topology output.
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

fn ids(value: &Value) -> Vec<u64> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect()
}

fn ranges(values: &[u64]) -> String {
    let values: BTreeSet<_> = values.iter().copied().collect();
    let mut runs = Vec::new();
    let mut current = None::<(u64, u64)>;
    for id in values {
        match current {
            Some((start, end)) if end.checked_add(1) == Some(id) => current = Some((start, id)),
            Some((start, end)) => {
                runs.push((start, end));
                current = Some((id, id));
            }
            None => current = Some((id, id)),
        }
    }
    if let Some(run) = current {
        runs.push(run);
    }
    if runs.is_empty() {
        return "none".into();
    }
    runs.into_iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn kind(cpu: &Value) -> &str {
    cpu["kind"].as_str().unwrap_or("unknown")
}
fn cpu_id(cpu: &Value) -> Option<u64> {
    cpu["id"].as_u64()
}
fn label(kind: &str, cpus: &[&Value]) -> String {
    let numbers: Vec<_> = cpus.iter().filter_map(|cpu| cpu_id(cpu)).collect();
    let mut pairs: BTreeSet<Vec<u64>> = BTreeSet::new();
    let mut cores: BTreeSet<Vec<u64>> = BTreeSet::new();
    for cpu in cpus {
        let mut siblings = ids(&cpu["siblings"]);
        if siblings.is_empty() {
            if let Some(id) = cpu_id(cpu) {
                siblings.push(id);
            }
        }
        siblings.sort_unstable();
        if siblings.len() > 1 {
            pairs.insert(siblings.clone());
        }
        cores.insert(siblings);
    }
    if pairs.is_empty() {
        return format!("{kind} {}", ranges(&numbers));
    }
    let pair_labels: Vec<_> = pairs.iter().map(|pair| ranges(pair)).collect();
    let starts: Option<Vec<_>> = pairs
        .iter()
        .map(|pair| match pair.as_slice() {
            [a, b] if a.checked_add(1) == Some(*b) => Some(*a),
            _ => None,
        })
        .collect();
    let consecutive = starts.as_ref().is_some_and(|starts| {
        starts.len() > 1
            && starts
                .windows(2)
                .all(|pair| matches!(pair, [a, b] if a.checked_add(2) == Some(*b)))
    });
    let pair_text = match (consecutive, pair_labels.first(), pair_labels.last()) {
        (true, Some(first), Some(last)) => format!("{first}..{last}"),
        _ => pair_labels.join(","),
    };
    format!(
        "{kind} {} ({} cores, siblings {pair_text})",
        ranges(&numbers),
        cores.len()
    )
}

/// Render the host record, retaining exact structured JSON for `--json`.
pub(crate) fn output(value: &Value, json: bool) -> Result<String> {
    if json {
        Ok(format!("{}\n", serde_json::to_string_pretty(value)?))
    } else {
        render(value)
    }
}

pub(crate) fn render(value: &Value) -> Result<String> {
    let mut out = String::new();
    for host in value.as_array().context("host response is not an array")? {
        let name = host["host"].as_str().context("host has no name")?;
        let source = match host["topology_source"].as_str() {
            Some("host_config") => "host config",
            Some("sysfs") => "sysfs",
            _ => "unknown",
        };
        writeln!(out, "{name} ({source})")?;
        let general = ids(&host["general_cpus"]);
        let tla = ids(&host["tla_cpus"]);
        let topology: Vec<_> = host["topology"].as_array().into_iter().flatten().collect();
        let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for cpu in &topology {
            groups.entry(kind(cpu)).or_default().push(cpu);
        }
        let mut labels = Vec::new();
        for name in ["performance", "efficiency", "unknown"] {
            if let Some(cpus) = groups.get(name) {
                labels.push(label(name, cpus));
            }
        }
        if labels.is_empty() {
            labels.push(format!(
                "unknown {}",
                ranges(&[general.as_slice(), tla.as_slice()].concat())
            ));
        }
        writeln!(out, "  {}", labels.join(", "))?;
        for (name, side) in [("general", general), ("tla", tla)] {
            let side: Vec<_> = side
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if side.is_empty() {
                writeln!(out, "  {name} none")?;
                continue;
            }
            let mut mixed = false;
            let parts: Vec<_> = side
                .chunk_by(|a, b| a.checked_add(1) == Some(*b))
                .map(|run| {
                    let kinds: BTreeSet<_> = run
                        .iter()
                        .map(|id| {
                            topology
                                .iter()
                                .find(|cpu| cpu_id(cpu) == Some(*id))
                                .map_or("unknown", |cpu| kind(cpu))
                        })
                        .collect();
                    let kinds: Vec<_> = ["performance", "efficiency", "unknown"]
                        .into_iter()
                        .filter(|name| kinds.contains(name))
                        .collect();
                    mixed |= kinds.len() > 1;
                    format!("{} ({})", ranges(run), kinds.join(", "))
                })
                .collect();
            writeln!(out, "  {name} {}", parts.join(", "))?;
            if mixed {
                writeln!(out, "  warning: a range mixes kinds")?;
            }
        }
        if let Some(disk) = host.get("disk_writes").and_then(Value::as_object) {
            let text = disk
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("disk: unknown");
            let alert = if disk.get("level").and_then(Value::as_str) == Some("warn") {
                " ALERT"
            } else {
                ""
            };
            writeln!(out, "  {text}{alert}")?;
        } else {
            writeln!(out, "  disk: not configured")?;
        }
        writeln!(
            out,
            "  state volume: {}",
            state_volume(&host["state_volume"])
        )?;
    }
    Ok(out)
}

fn state_volume(sizes: &Value) -> String {
    if sizes.is_null() {
        return "unknown".into();
    }
    let mut line = ["database", "backups", "attempts", "archives", "samples"]
        .map(|kind| {
            if sizes["incomplete"][kind] == "unknown" {
                return format!("{kind} unknown");
            }
            let size = sizes[format!("{kind}_bytes")]
                .as_u64()
                .map_or_else(|| "unknown".into(), crate::client::written_size);
            let partial = if sizes["incomplete"][kind] == "partial" {
                " (partial)"
            } else {
                ""
            };
            format!("{kind} {size}{partial}")
        })
        .join(", ");
    if sizes["partial"] == true {
        line.push_str(" (partial)");
    }
    line
}

fn map_client_error<T, R>(
    label: &str,
    result: std::result::Result<T, wrq_api::client::Error<R>>,
) -> Result<T>
where
    wrq_api::client::Error<R>: std::error::Error + Send + Sync + 'static,
{
    match result {
        Ok(value) => Ok(value),
        Err(wrq_api::client::Error::Transport(error)) => {
            Err(crate::transport::HttpFault(format!("HTTP {label} request failed: {error}")).into())
        }
        Err(wrq_api::client::Error::Decode {
            status, message, ..
        }) => Err(crate::transport::decode_fault(
            &format!("HTTP {label} response"),
            status,
            &message,
        )),
        Err(wrq_api::client::Error::Unlisted { status, .. })
            if matches!(status.as_u16(), 502..=504) =>
        {
            Err(
                crate::transport::HttpFault(format!("HTTP {label} request failed: {status}"))
                    .into(),
            )
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn fetch(base: &str) -> Result<Value> {
    anyhow::ensure!(
        !base.is_empty(),
        "wrq hosts requires a configured coordinator URL or WRQ_URL"
    );
    let timeout = crate::transport::call_seconds()?;
    let transport =
        crate::http_transport::UreqTransport::new(std::time::Duration::from_secs(timeout));
    crate::transport::retry(|_| {
        let hosts = map_client_error(
            "hosts",
            pollster::block_on(wrq_api::client::wrq::hosts::send(
                &transport,
                base,
                &wrq_api::client::wrq::hosts::Request {},
            )),
        )?;
        Ok(serde_json::to_value(hosts)?)
    })
}

/// Render read-only cached peer queues for `wrq hosts` text output.
pub(crate) fn peer_queues_text(peers: &[wrq_api::types::PeerQueueView]) -> String {
    let mut out = String::new();
    for peer in peers {
        let state = if peer.stale { "stale" } else { "fresh" };
        out.push_str(&format!(
            "peer {} ({state}, {} queued)\n",
            peer.peer_name,
            peer.entries.len()
        ));
        for entry in &peer.entries {
            let branch = entry
                .branch
                .as_deref()
                .map_or_else(String::new, |b| format!(" ({b})"));
            out.push_str(&format!(
                "  {} {}{branch} {} {} {}c {}MiB cap={}s wait={}s\n",
                entry.project,
                entry.job_name,
                entry.kind,
                entry.platform,
                entry.cpus,
                entry.memory_mib,
                entry.timeout_secs,
                entry.wait_secs,
            ));
        }
    }
    out
}

/// Render active local steal placeholders for `wrq hosts` text output.
pub(crate) fn steal_placeholders_text(
    placeholders: &[wrq_api::types::StealPlaceholderView],
) -> String {
    let mut out = String::new();
    for ph in placeholders {
        let branch = ph
            .branch
            .as_deref()
            .map_or_else(String::new, |b| format!(" ({b})"));
        out.push_str(&format!(
            "stealing from {}: {} / {}{branch} · {}, {}c, {} MiB on {} [{}]\n",
            ph.peer_name,
            ph.project,
            ph.job_name,
            ph.kind,
            ph.cpus,
            ph.memory_mib,
            ph.host,
            ph.stage,
        ));
    }
    out
}

fn fetch_peer_status(
    base: &str,
    timeout: u64,
) -> (
    Vec<wrq_api::types::PeerQueueView>,
    Vec<wrq_api::types::StealPlaceholderView>,
) {
    let transport =
        crate::http_transport::UreqTransport::new(std::time::Duration::from_secs(timeout));
    pollster::block_on(wrq_api::client::wrq::status::send(
        &transport,
        base,
        &wrq_api::client::wrq::status::Request {},
    ))
    .ok()
    .map_or_else(
        || (Vec::new(), Vec::new()),
        |status| {
            (
                status.peer_queues.unwrap_or_default(),
                status.steal_placeholders.unwrap_or_default(),
            )
        },
    )
}

pub(crate) fn run(json: bool, out: &mut impl std::io::Write) -> Result<u8> {
    let settings = crate::config::effective()?;
    let base = std::env::var("WRQ_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or(settings.url.value);
    let hosts = fetch(&base)?;
    write!(out, "{}", output(&hosts, json)?)?;
    if !json {
        let timeout = crate::transport::call_seconds()?;
        let (peers, placeholders) = fetch_peer_status(&base, timeout);
        if !peers.is_empty() {
            write!(out, "{}", peer_queues_text(&peers))?;
        }
        if !placeholders.is_empty() {
            write!(out, "{}", steal_placeholders_text(&placeholders))?;
        }
    }
    Ok(0)
}

fn format_cap(secs: u64) -> String {
    if secs.is_multiple_of(3600) && secs >= 3600 {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) && secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

fn format_gib(mib: u64) -> String {
    if mib.is_multiple_of(1024) {
        format!("{} GiB", mib / 1024)
    } else {
        let tenths = mib.saturating_mul(10).saturating_add(512) / 1024;
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    }
}

fn format_sizes_block(sizes: &Value, indent: &str, out: &mut String) -> Result<()> {
    for name in ["small", "medium", "big"] {
        let Some(spec) = sizes.get(name) else {
            continue;
        };
        let cpus = spec["cpus"].as_u64().unwrap_or(0);
        let mem = format_gib(spec["memory_mib"].as_u64().unwrap_or(0));
        let cap = format_cap(spec["time_cap_secs"].as_u64().unwrap_or(0));
        let disk = spec["disk_cap_mib"]
            .as_u64()
            .map_or_else(String::new, |mib| format!(", disk cap {}", format_gib(mib)));
        writeln!(
            out,
            "{indent}{name:<6}  {cpus:>2} CPUs  {mem:>8}  {cap} cap{disk}"
        )?;
    }
    Ok(())
}

pub(crate) fn sizes_output(config: &Value, json: bool) -> Result<String> {
    if json {
        if let Some(hosts) = config["hosts"].as_array() {
            let map: BTreeMap<_, _> = hosts
                .iter()
                .filter_map(|h| Some((h["host"].as_str()?, h["config"]["sizes"].clone())))
                .collect();
            return Ok(format!("{}\n", serde_json::to_string_pretty(&map)?));
        }
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&config["config"]["sizes"])?
        ));
    }
    let mut out = String::new();
    if let Some(hosts) = config["hosts"].as_array() {
        let first = hosts.first().map(|h| &h["config"]["sizes"]);
        let all_same = first.is_some_and(|f| hosts.iter().all(|h| &h["config"]["sizes"] == f));
        if all_same {
            if let Some(sizes) = first {
                format_sizes_block(sizes, "", &mut out)?;
            }
        } else {
            for host in hosts {
                let name = host["host"].as_str().unwrap_or("unknown");
                writeln!(out, "{name}:")?;
                format_sizes_block(&host["config"]["sizes"], "  ", &mut out)?;
            }
        }
    } else if let Some(sizes) = config.get("config").and_then(|c| c.get("sizes")) {
        format_sizes_block(sizes, "", &mut out)?;
    }
    Ok(out)
}

pub(crate) fn fetch_config(base: &str) -> Result<Value> {
    anyhow::ensure!(
        !base.is_empty(),
        "wrq tla sizes requires a configured coordinator URL or WRQ_URL"
    );
    let timeout = crate::transport::call_seconds()?;
    let transport =
        crate::http_transport::UreqTransport::new(std::time::Duration::from_secs(timeout));
    crate::transport::retry(|_| {
        let config = map_client_error(
            "config",
            pollster::block_on(wrq_api::client::wrq::config::send(
                &transport,
                base,
                &wrq_api::client::wrq::config::Request {},
            )),
        )?;
        Ok(serde_json::to_value(config)?)
    })
}

pub(crate) fn run_sizes(json: bool, out: &mut impl std::io::Write) -> Result<u8> {
    let settings = crate::config::effective()?;
    let base = std::env::var("WRQ_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or(settings.url.value);
    let config = fetch_config(&base)?;
    write!(out, "{}", sizes_output(&config, json)?)?;
    Ok(0)
}
