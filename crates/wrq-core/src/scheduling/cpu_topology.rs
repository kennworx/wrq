//! CPU topology facts, independent of filesystem access and admission.

use crate::CpuId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Core kind of a logical CPU. A non-hybrid host uses performance for all CPUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuKind {
    /// A performance core, or a core on a non-hybrid host.
    Performance,
    /// An efficiency core.
    Efficiency,
}

/// One logical CPU and its physical core's logical CPUs (including itself).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuTopologyEntry {
    /// Logical CPU id.
    pub id: CpuId,
    /// Core kind.
    pub kind: CpuKind,
    /// Kernel core id (not necessarily unique across packages).
    pub core_id: u32,
    /// The complete thread sibling list, including this CPU.
    pub siblings: Vec<CpuId>,
}

/// The source of the runner's topology.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuTopologySource {
    /// Topology read from sysfs.
    Sysfs,
    /// Operator override.
    HostConfig,
    /// No reliable topology was available.
    #[default]
    Unknown,
}

/// Topology of the CPUs described by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuTopology {
    /// Where the runner obtained the topology.
    #[serde(default)]
    pub source: CpuTopologySource,
    /// Logical CPUs.
    pub cpus: Vec<CpuTopologyEntry>,
}

/// Sysfs contents for one logical CPU; missing topology is allowed.
pub struct CpuFacts<'a> {
    /// Logical CPU id.
    pub id: CpuId,
    /// Contents of `topology/core_id`.
    pub core_id: Option<&'a str>,
    /// Contents of `topology/thread_siblings_list`.
    pub thread_siblings_list: Option<&'a str>,
}

/// An invalid sysfs fact, naming its source.
#[derive(Debug, thiserror::Error)]
#[error("invalid CPU topology in {file}: {detail}")]
pub struct CpuTopologyError {
    file: String,
    detail: String,
}

fn error(file: &str, detail: &str) -> CpuTopologyError {
    CpuTopologyError {
        file: file.into(),
        detail: detail.into(),
    }
}

fn list(text: &str, file: &str) -> Result<Vec<u32>, CpuTopologyError> {
    let mut ids = BTreeSet::new();
    for part in text.trim().split(',') {
        let (start, end) = part.split_once('-').unwrap_or((part, part));
        let start: u32 = start
            .parse()
            .map_err(|_error| error(file, "invalid CPU list"))?;
        let end: u32 = end
            .parse()
            .map_err(|_error| error(file, "invalid CPU list"))?;
        if end < start || end - start > 1_000_000 {
            return Err(error(file, "invalid CPU range"));
        }
        ids.extend(start..=end);
    }
    Ok(ids.into_iter().collect())
}

impl CpuTopology {
    /// Parse hybrid CPU lists and per-CPU facts without reading the filesystem.
    /// When both hybrid lists are absent, all CPUs are treated as one kind.
    ///
    /// # Errors
    /// Returns the name of an invalid or inconsistent sysfs file.
    pub fn parse(
        core: Option<&str>,
        atom: Option<&str>,
        facts: &[CpuFacts<'_>],
    ) -> Result<Self, CpuTopologyError> {
        let (performance, efficiency) = match (core, atom) {
            (None, None) => (None, None),
            (Some(core), Some(atom)) => (
                Some(list(core, "cpu_core/cpus")?),
                Some(list(atom, "cpu_atom/cpus")?),
            ),
            _ => {
                return Err(error(
                    "cpu_core/cpus or cpu_atom/cpus",
                    "both hybrid lists are required",
                ))
            }
        };
        let mut cpus = Vec::with_capacity(facts.len());
        for fact in facts {
            let kind = match (&performance, &efficiency) {
                (Some(p), Some(e)) => match (p.contains(&fact.id), e.contains(&fact.id)) {
                    (true, false) => CpuKind::Performance,
                    (false, true) => CpuKind::Efficiency,
                    _ => {
                        return Err(error(
                            "cpu_core/cpus or cpu_atom/cpus",
                            "CPU must belong to exactly one kind",
                        ))
                    }
                },
                _ => CpuKind::Performance,
            };
            let core_file = format!("cpu{}/topology/core_id", fact.id);
            let sibling_file = format!("cpu{}/topology/thread_siblings_list", fact.id);
            let parsed_core = fact.core_id.map_or(Ok(fact.id), |s| {
                s.trim()
                    .parse()
                    .map_err(|_error| error(&core_file, "invalid core id"))
            })?;
            let core_id = if fact.thread_siblings_list.is_some() {
                parsed_core
            } else {
                fact.id
            };
            let siblings = fact
                .thread_siblings_list
                .map_or(Ok(vec![fact.id]), |s| list(s, &sibling_file))?;
            if !siblings.contains(&fact.id) {
                return Err(error(&sibling_file, "list omits CPU"));
            }
            cpus.push(CpuTopologyEntry {
                id: fact.id,
                kind,
                core_id,
                siblings,
            });
        }
        let topology = Self {
            cpus,
            source: CpuTopologySource::Unknown,
        };
        topology.validate("sysfs topology")?;
        Ok(topology)
    }

    pub(crate) fn validate(&self, source: &str) -> Result<(), CpuTopologyError> {
        let ids: BTreeSet<_> = self.cpus.iter().map(|cpu| cpu.id).collect();
        if ids.len() != self.cpus.len() {
            return Err(error(source, "duplicate CPU id"));
        }
        for cpu in &self.cpus {
            let file = if source == "sysfs topology" {
                format!("cpu{}/topology/thread_siblings_list", cpu.id)
            } else {
                source.to_owned()
            };
            let siblings: BTreeSet<_> = cpu.siblings.iter().copied().collect();
            if siblings.len() != cpu.siblings.len() || !siblings.contains(&cpu.id) {
                return Err(error(&file, "invalid sibling list"));
            }
            for sibling in &siblings {
                let other = self
                    .cpus
                    .iter()
                    .find(|entry| entry.id == *sibling)
                    .ok_or_else(|| error(&file, "sibling is not in topology"))?;
                let other_siblings: BTreeSet<_> = other.siblings.iter().copied().collect();
                if siblings != other_siblings
                    || cpu.kind != other.kind
                    || cpu.core_id != other.core_id
                {
                    return Err(error(&file, "siblings disagree"));
                }
            }
        }
        Ok(())
    }
}
