//! Read CPU topology once, without making startup depend on sysfs.
use std::{fs, io, path::Path};
use wrq_core::{CpuFacts, CpuKind, CpuTopology, CpuTopologyEntry, HostConfig, Side};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Sysfs,
    HostConfig,
    Unknown,
}

struct Facts {
    id: u32,
    core: Option<String>,
    siblings: Option<String>,
}
struct Sysfs {
    core: Option<String>,
    atom: Option<String>,
    cpus: Vec<Facts>,
}

fn optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_sysfs(root: &Path) -> io::Result<Sysfs> {
    let devices = root.join("devices");
    let mut cpus = Vec::new();
    for entry in fs::read_dir(devices.join("system/cpu"))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("cpu"))
            .and_then(|s| s.parse().ok())
        else {
            continue;
        };
        let topology = entry.path().join("topology");
        cpus.push(Facts {
            id,
            core: optional(&topology.join("core_id"))?,
            siblings: optional(&topology.join("thread_siblings_list"))?,
        });
    }
    cpus.sort_by_key(|cpu| cpu.id);
    if cpus.is_empty() {
        return Err(io::Error::other("no CPUs in sysfs"));
    }
    Ok(Sysfs {
        core: optional(&devices.join("cpu_core/cpus"))?,
        atom: optional(&devices.join("cpu_atom/cpus"))?,
        cpus,
    })
}

pub(crate) fn discover(root: &Path, config: &HostConfig) -> (CpuTopology, Source) {
    if let Some(topology) = config.cpu_topology(None) {
        return (topology, Source::HostConfig);
    }
    let topology = read_sysfs(root).ok().and_then(|sys| {
        let facts: Vec<_> = sys
            .cpus
            .iter()
            .map(|cpu| CpuFacts {
                id: cpu.id,
                core_id: cpu.core.as_deref(),
                thread_siblings_list: cpu.siblings.as_deref(),
            })
            .collect();
        CpuTopology::parse(sys.core.as_deref(), sys.atom.as_deref(), &facts).ok()
    });
    if let Some(mut topology) = topology {
        topology.source = wrq_core::CpuTopologySource::Sysfs;
        return (topology, Source::Sysfs);
    }
    let cpus = config
        .home(Side::Tla)
        .iter()
        .chain(config.home(Side::General))
        .map(|&id| CpuTopologyEntry {
            id,
            kind: CpuKind::Performance,
            core_id: id,
            siblings: vec![id],
        })
        .collect();
    (
        CpuTopology {
            cpus,
            source: wrq_core::CpuTopologySource::Unknown,
        },
        Source::Unknown,
    )
}

/// Discover this runner's topology, logging its source and any configured IDs missing from sysfs.
pub fn runner_topology(config: &HostConfig) -> CpuTopology {
    select_topology(Path::new("/sys"), config)
}

pub(crate) fn select_topology(root: &Path, config: &HostConfig) -> CpuTopology {
    let (topology, source) = discover(root, config);
    eprintln!(
        "wrq: cpu topology {}",
        match source {
            Source::Sysfs => "from sysfs",
            Source::HostConfig => "from the host config",
            Source::Unknown => "unknown: every CPU one kind",
        }
    );
    if source == Source::Sysfs {
        let missing: Vec<_> = config
            .home(Side::Tla)
            .iter()
            .chain(config.home(Side::General))
            .filter(|id| !topology.cpus.iter().any(|cpu| cpu.id == **id))
            .collect();
        if !missing.is_empty() {
            eprintln!("wrq: CPU topology missing configured ids {missing:?}");
        }
    }
    topology
}
