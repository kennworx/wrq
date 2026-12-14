//! Fixed hardware topology fixtures.
use wrq_core::{CpuFacts, CpuKind, CpuTopology, HostConfig};

fn facts<'a>(ids: &'a [String], siblings: &'a [String]) -> Vec<CpuFacts<'a>> {
    ids.iter()
        .zip(siblings)
        .enumerate()
        .map(|(id, (core_id, siblings))| CpuFacts {
            id: u32::try_from(id).unwrap(),
            core_id: Some(core_id),
            thread_siblings_list: Some(siblings),
        })
        .collect()
}

#[test]
fn hybrid_and_nonhybrid_topologies() {
    let ids: Vec<_> = (0..32)
        .map(|id| {
            if id < 16 {
                (id / 2).to_string()
            } else {
                id.to_string()
            }
        })
        .collect();
    let siblings: Vec<_> = (0..32)
        .map(|id| {
            if id < 16 {
                format!("{}-{}", id / 2 * 2, id / 2 * 2 + 1)
            } else {
                id.to_string()
            }
        })
        .collect();
    let input = facts(&ids, &siblings);
    let topology = CpuTopology::parse(Some("0-15"), Some("16-31"), &input).unwrap();
    for cpu in &topology.cpus {
        assert_eq!(
            cpu.kind,
            if cpu.id < 16 {
                CpuKind::Performance
            } else {
                CpuKind::Efficiency
            }
        );
        assert_eq!(cpu.core_id, ids[cpu.id as usize].parse::<u32>().unwrap());
        assert_eq!(
            cpu.siblings,
            if cpu.id < 16 {
                vec![cpu.id / 2 * 2, cpu.id / 2 * 2 + 1]
            } else {
                vec![cpu.id]
            }
        );
    }
    let uniform = CpuTopology::parse(None, None, &input).unwrap();
    assert!(uniform
        .cpus
        .iter()
        .all(|cpu| cpu.kind == CpuKind::Performance));
    assert_eq!(uniform.cpus[1].siblings, vec![0, 1]);
}

#[test]
fn missing_siblings_and_override() {
    let input = [CpuFacts {
        id: 4,
        core_id: None,
        thread_siblings_list: None,
    }];
    let topology = CpuTopology::parse(None, None, &input).unwrap();
    assert_eq!(topology.cpus[0].core_id, 4);
    assert_eq!(topology.cpus[0].siblings, vec![4]);
    let config = HostConfig::parse("[cpus]\ntla=[]\ngeneral=[4]\ntopology=[{id=4,kind='efficiency',core_id=7,siblings=[4]}]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n").unwrap();
    assert_eq!(
        config.cpu_topology(Some(topology)).unwrap().cpus[0].kind,
        CpuKind::Efficiency
    );
}

#[test]
fn inconsistent_topologies_are_refused() {
    let facts = |id, siblings| CpuFacts {
        id,
        core_id: Some("0"),
        thread_siblings_list: Some(siblings),
    };
    for input in [
        vec![facts(0, "0-1"), facts(1, "1")],
        vec![facts(0, "0-1")],
        vec![facts(0, "0"), facts(0, "0")],
    ] {
        let error = CpuTopology::parse(None, None, &input)
            .unwrap_err()
            .to_string();
        assert!(error.contains("topology"), "{error}");
    }
    for topology in [
        "[{id=0,kind='performance',core_id=0,siblings=[0]},{id=0,kind='performance',core_id=0,siblings=[0]}]",
        "[{id=0,kind='performance',core_id=0,siblings=[0]}]",
        "[{id=0,kind='performance',core_id=0,siblings=[0]},{id=2,kind='performance',core_id=0,siblings=[2]}]",
        "[{id=0,kind='performance',core_id=0,siblings=[0,1]},{id=1,kind='performance',core_id=0,siblings=[1]}]",
        "[{id=0,kind='performance',core_id=0,siblings=[0,2]},{id=1,kind='performance',core_id=0,siblings=[1]}]",
    ] {
        let text = format!("[cpus]\ntla=[]\ngeneral=[0,1]\ntopology={topology}\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n");
        assert!(HostConfig::parse(&text).unwrap_err().to_string().contains("cpus.topology"));
    }
}

#[test]
fn topology_is_kept_in_the_host_record() {
    let config =
        HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='8GiB'\nreserve='1GiB'")
            .unwrap();
    let mut ledger = wrq_core::Ledger::new(config);
    let topology = CpuTopology::parse(
        None,
        None,
        &[CpuFacts {
            id: 0,
            core_id: None,
            thread_siblings_list: None,
        }],
    )
    .unwrap();
    ledger.observe_topology(Some(topology.clone()));
    let restored: wrq_core::Ledger =
        serde_norway::from_str(&serde_norway::to_string(&ledger).unwrap()).unwrap();
    assert_eq!(restored.topology(), Some(&topology));
}

#[test]
fn malformed_facts_name_the_file() {
    let bad = [CpuFacts {
        id: 4,
        core_id: Some("bad"),
        thread_siblings_list: Some("4"),
    }];
    assert!(CpuTopology::parse(None, None, &bad)
        .unwrap_err()
        .to_string()
        .contains("cpu4/topology/core_id"));
    let bad = [CpuFacts {
        id: 4,
        core_id: Some("1"),
        thread_siblings_list: Some("bad"),
    }];
    assert!(CpuTopology::parse(None, None, &bad)
        .unwrap_err()
        .to_string()
        .contains("cpu4/topology/thread_siblings_list"));
    assert!(CpuTopology::parse(Some("bad"), Some("4"), &bad)
        .unwrap_err()
        .to_string()
        .contains("cpu_core/cpus"));
    assert!(CpuTopology::parse(Some("4"), None, &bad).is_err());
    assert!(CpuTopology::parse(Some("4"), Some("4"), &bad).is_err());
    assert!(CpuTopology::parse(Some("3"), Some("2"), &bad).is_err());
    assert!(CpuTopology::parse(Some("4-2"), Some("3"), &bad).is_err());
    assert!(CpuTopology::parse(Some("4-x"), Some("3"), &bad).is_err());
    let omitted = [CpuFacts {
        id: 4,
        core_id: Some("1"),
        thread_siblings_list: Some("2-3"),
    }];
    assert!(CpuTopology::parse(None, None, &omitted).is_err());
    let no_siblings = [CpuFacts {
        id: 4,
        core_id: Some("1"),
        thread_siblings_list: None,
    }];
    assert_eq!(
        CpuTopology::parse(None, None, &no_siblings).unwrap().cpus[0].core_id,
        4
    );
}
