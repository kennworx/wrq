//! A pure, topology-aware CPU choice. The ledger calls it for exclusive TLA CPU loans.
use crate::{CpuId, CpuKind, CpuTopology};
use std::collections::BTreeSet;

/// The currently free logical CPU ids.
pub type CpuSet = BTreeSet<CpuId>;

/// Which core kind a job requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindPolicy {
    /// Prefer one kind but allow the other if necessary.
    Prefer(CpuKind),
    /// Require one kind.
    Require(CpuKind),
    /// No kind preference.
    Any,
}

/// A CPU selection, including any rounding needed for whole cores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuPick {
    /// Chosen logical CPU ids.
    pub ids: Vec<CpuId>,
    /// The original request, when the choice rounded it up.
    pub rounded_from: Option<u32>,
    rounded_cores: usize,
}

impl CpuPick {
    /// Human-readable rounding notice, if the request was rounded up.
    pub fn rounding_notice(&self) -> Option<String> {
        self.rounded_from.map(|from| {
            format!(
                "rounded up from {from} to {} CPUs ({} cores)",
                self.ids.len(),
                self.rounded_cores
            )
        })
    }
}

/// A job could not obtain the requested CPUs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct WaitReason {
    message: String,
}

fn available(topology: &CpuTopology, free: &CpuSet, kind: CpuKind) -> Vec<Vec<CpuId>> {
    let mut cores: Vec<_> = topology
        .cpus
        .iter()
        .filter(|cpu| {
            cpu.kind == kind
                && free.contains(&cpu.id)
                && (kind == CpuKind::Efficiency || cpu.siblings.iter().all(|id| free.contains(id)))
        })
        .map(|cpu| {
            let mut siblings = if kind == CpuKind::Efficiency {
                vec![cpu.id]
            } else {
                cpu.siblings.clone()
            };
            siblings.sort_unstable();
            (cpu.core_id, siblings)
        })
        .collect();
    cores.sort_unstable();
    cores.dedup();
    cores.into_iter().map(|(_, siblings)| siblings).collect()
}

fn choose(cores: &[Vec<CpuId>], ask: usize) -> Vec<Vec<CpuId>> {
    let mut selected = Vec::new();
    let mut count = 0;
    for core in cores {
        if count >= ask {
            break;
        }
        count += core.len();
        selected.push(core.clone());
    }
    selected
}

fn pick(groups: Vec<Vec<CpuId>>, ask: u32) -> CpuPick {
    let cores = groups.len();
    let mut ids: Vec<_> = groups.into_iter().flatten().collect();
    ids.sort_unstable();
    CpuPick {
        rounded_from: (ids.len() > ask as usize).then_some(ask),
        ids,
        rounded_cores: cores,
    }
}

/// Pick CPUs from `free`; a performance core is usable only when every sibling is free.
/// `Any` with mixing enabled preserves the existing logical-CPU selection.
///
/// # Errors
/// Returns a reason when the requested CPUs cannot be supplied under the policy.
pub fn pick_cpus(
    topology: &CpuTopology,
    free: &CpuSet,
    ask: u32,
    policy: KindPolicy,
    mix: bool,
) -> Result<CpuPick, WaitReason> {
    if policy == KindPolicy::Any && mix {
        let ids =
            crate::pinning::pick_cpus(&free.iter().copied().collect::<Vec<_>>(), ask as usize);
        if ids.len() < ask as usize {
            return Err(WaitReason {
                message: format!("needs {ask} CPUs: {} free", ids.len()),
            });
        }
        return Ok(CpuPick {
            rounded_cores: 0,
            ids,
            rounded_from: None,
        });
    }
    let performance = available(topology, free, CpuKind::Performance);
    let efficiency = available(topology, free, CpuKind::Efficiency);
    let (first, second) = match policy {
        KindPolicy::Prefer(CpuKind::Efficiency) | KindPolicy::Require(CpuKind::Efficiency) => {
            (&efficiency, &performance)
        }
        _ => (&performance, &efficiency),
    };
    let candidate = choose(first, ask as usize);
    let count: usize = candidate.iter().map(Vec::len).sum();
    if count >= ask as usize {
        return Ok(pick(candidate, ask));
    }
    if !matches!(policy, KindPolicy::Require(_)) {
        let alternative = choose(second, ask as usize);
        if alternative.iter().map(Vec::len).sum::<usize>() >= ask as usize {
            return Ok(pick(alternative, ask));
        }
        if mix {
            let mut combined = candidate;
            combined.extend(choose(second, ask as usize - count));
            if combined.iter().map(Vec::len).sum::<usize>() >= ask as usize {
                return Ok(pick(combined, ask));
            }
        }
    }
    let p: usize = performance.iter().map(Vec::len).sum();
    let e: usize = efficiency.iter().map(Vec::len).sum();
    let suffix = match policy {
        KindPolicy::Require(CpuKind::Performance) => " but the job is asked for performance",
        KindPolicy::Require(CpuKind::Efficiency) => " but the job is asked for efficiency",
        _ => "",
    };
    let constraint = if mix && !matches!(policy, KindPolicy::Require(_)) {
        ""
    } else {
        " of one kind"
    };
    Err(WaitReason {
        message: format!(
            "needs {ask} CPUs{constraint}: {p} performance threads free ({} cores), {e} efficiency free{suffix}",
            performance.len()
        ),
    })
}
