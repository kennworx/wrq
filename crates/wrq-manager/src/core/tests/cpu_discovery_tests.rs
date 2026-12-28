use crate::cpu_discovery::{discover, select_topology, Source};
use std::fs;
use wrq_core::{CpuKind, HostConfig};

fn config(extra: &str) -> HostConfig {
    HostConfig::parse(&format!(
        "[cpus]\ntla=[0,1]\ngeneral=[2]\n{extra}\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n"
    ))
    .unwrap()
}

#[test]
fn discovers_sysfs_and_falls_back() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let sys = root.path();
    for (id, core, siblings) in [(0, "0", "0-1"), (1, "0", "0-1"), (2, "2", "2")] {
        let dir = sys.join(format!("devices/system/cpu/cpu{id}/topology"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("core_id"), core).unwrap();
        fs::write(dir.join("thread_siblings_list"), siblings).unwrap();
    }
    for id in 3..32 {
        let dir = sys.join(format!("devices/system/cpu/cpu{id}/topology"));
        fs::create_dir_all(&dir).unwrap();
        let (core, siblings) = if id < 16 {
            (id / 2, format!("{}-{}", id / 2 * 2, id / 2 * 2 + 1))
        } else {
            (id, id.to_string())
        };
        fs::write(dir.join("core_id"), core.to_string()).unwrap();
        fs::write(dir.join("thread_siblings_list"), siblings).unwrap();
    }
    // Rewrite CPUs 2 and 3 as the second performance core.
    let cpu2 = sys.join("devices/system/cpu/cpu2/topology");
    fs::write(cpu2.join("core_id"), "1").unwrap();
    fs::write(cpu2.join("thread_siblings_list"), "2-3").unwrap();
    for (kind, cpus) in [("cpu_core", "0-15"), ("cpu_atom", "16-31")] {
        let dir = sys.join("devices").join(kind);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cpus"), cpus).unwrap();
    }
    let override_config = config("topology=[{id=0,kind='performance',core_id=0,siblings=[0,1]},{id=1,kind='performance',core_id=0,siblings=[0,1]},{id=2,kind='efficiency',core_id=2,siblings=[2]}]");
    assert_eq!(discover(sys, &override_config).1, Source::HostConfig);
    assert_eq!(select_topology(sys, &override_config).cpus.len(), 3);
    assert_eq!(select_topology(sys, &config("")).cpus.len(), 32);
    let missing = HostConfig::parse(
        "[cpus]\ntla=[0,1]\ngeneral=[99]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    assert_eq!(select_topology(sys, &missing).cpus.len(), 32);
    let (topology, source) = discover(sys, &config(""));
    assert_eq!(source, Source::Sysfs);
    assert_eq!(topology.source, wrq_core::CpuTopologySource::Sysfs);
    assert_eq!(topology.cpus[0].siblings, vec![0, 1]);
    assert_eq!(topology.cpus.len(), 32);
    assert_eq!(topology.cpus[15].kind, CpuKind::Performance);
    assert_eq!(topology.cpus[16].kind, CpuKind::Efficiency);
    fs::remove_dir_all(sys.join("devices/cpu_core")).unwrap();
    fs::remove_dir_all(sys.join("devices/cpu_atom")).unwrap();
    let (topology, source) = discover(sys, &config(""));
    assert_eq!(source, Source::Sysfs);
    assert!(topology
        .cpus
        .iter()
        .all(|cpu| cpu.kind == CpuKind::Performance));
    let bad = sys.join("devices/system/cpu/cpu0/topology/core_id");
    fs::remove_file(&bad).unwrap();
    fs::create_dir(&bad).unwrap();
    assert_eq!(discover(sys, &config("")).1, Source::Unknown);
    fs::remove_dir_all(sys.join("devices/system/cpu")).unwrap();
    let (topology, source) = discover(sys, &config(""));
    assert_eq!(source, Source::Unknown);
    assert_eq!(topology.source, wrq_core::CpuTopologySource::Unknown);
    assert_eq!(topology.cpus.len(), 3);
    assert_eq!(select_topology(sys, &config("")).cpus.len(), 3);
    let (topology, source) = discover(sys, &override_config);
    assert_eq!(source, Source::HostConfig);
    assert_eq!(topology.source, wrq_core::CpuTopologySource::HostConfig);
    assert_eq!(topology.cpus[2].kind, CpuKind::Efficiency);
}
