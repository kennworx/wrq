use crate::{pick_cpus, CpuFacts, CpuKind, CpuSet, CpuTopology, KindPolicy};

fn hybrid_topology() -> CpuTopology {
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
    let facts: Vec<_> = ids
        .iter()
        .zip(&siblings)
        .enumerate()
        .map(|(id, (core, siblings))| CpuFacts {
            id: u32::try_from(id).unwrap(),
            core_id: Some(core),
            thread_siblings_list: Some(siblings),
        })
        .collect();
    let mut topology = CpuTopology::parse(Some("0-15"), Some("16-31"), &facts).unwrap();
    topology.source = crate::CpuTopologySource::Sysfs;
    topology
}

#[test]
fn whole_performance_cores_and_odd_rounding() {
    let topology = hybrid_topology();
    let free: CpuSet = (0..32).collect();
    let picked = pick_cpus(
        &topology,
        &free,
        8,
        KindPolicy::Require(CpuKind::Performance),
        false,
    )
    .unwrap();
    assert_eq!(picked.ids, (0..8).collect::<Vec<_>>());
    assert_eq!(picked.rounded_from, None);
    assert_eq!(picked.rounding_notice(), None);
    let odd = pick_cpus(
        &topology,
        &free,
        7,
        KindPolicy::Require(CpuKind::Performance),
        false,
    )
    .unwrap();
    assert_eq!(odd.ids, (0..8).collect::<Vec<_>>());
    assert_eq!(odd.rounded_from, Some(7));
    assert_eq!(
        odd.rounding_notice().as_deref(),
        Some("rounded up from 7 to 8 CPUs (4 cores)")
    );
}

#[test]
fn partial_siblings_cannot_be_split_or_mixed_when_forbidden() {
    let topology = hybrid_topology();
    let free: CpuSet = (0..16).step_by(2).chain(16..32).collect();
    let error = pick_cpus(
        &topology,
        &free,
        8,
        KindPolicy::Require(CpuKind::Performance),
        false,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "needs 8 CPUs of one kind: 0 performance threads free (0 cores), 16 efficiency free but the job is asked for performance");
    let free: CpuSet = (0..6).chain(16..20).collect();
    assert!(pick_cpus(&topology, &free, 8, KindPolicy::Any, false).is_err());
    let free: CpuSet = (0..6).chain(16..32).collect();
    assert_eq!(pick_cpus(&topology, &free, 8, KindPolicy::Require(CpuKind::Performance), false).unwrap_err().to_string(), "needs 8 CPUs of one kind: 6 performance threads free (3 cores), 16 efficiency free but the job is asked for performance");
}

#[test]
fn policy_preference_and_mix() {
    let topology = hybrid_topology();
    let free: CpuSet = (0..6).chain(16..20).collect();
    let require = pick_cpus(
        &topology,
        &free,
        8,
        KindPolicy::Require(CpuKind::Performance),
        true,
    )
    .unwrap_err();
    assert_eq!(require.to_string(), "needs 8 CPUs of one kind: 6 performance threads free (3 cores), 4 efficiency free but the job is asked for performance");
    let mixed = pick_cpus(
        &topology,
        &free,
        8,
        KindPolicy::Prefer(CpuKind::Performance),
        true,
    )
    .unwrap();
    assert_eq!(mixed.ids, vec![0, 1, 2, 3, 4, 5, 16, 17]);
    assert_eq!(
        pick_cpus(
            &topology,
            &free,
            8,
            KindPolicy::Prefer(CpuKind::Efficiency),
            true
        )
        .unwrap()
        .ids,
        vec![0, 1, 2, 3, 16, 17, 18, 19]
    );
    assert_eq!(
        pick_cpus(
            &topology,
            &free,
            12,
            KindPolicy::Prefer(CpuKind::Performance),
            true
        )
        .unwrap_err()
        .to_string(),
        "needs 12 CPUs: 6 performance threads free (3 cores), 4 efficiency free"
    );
    assert!(pick_cpus(
        &topology,
        &free,
        8,
        KindPolicy::Prefer(CpuKind::Performance),
        false
    )
    .is_err());
    let free: CpuSet = (0..4).chain(16..24).collect();
    assert_eq!(
        pick_cpus(
            &topology,
            &free,
            8,
            KindPolicy::Prefer(CpuKind::Performance),
            false
        )
        .unwrap()
        .ids,
        (16..24).collect::<Vec<_>>()
    );
    assert_eq!(
        pick_cpus(
            &topology,
            &free,
            2,
            KindPolicy::Prefer(CpuKind::Efficiency),
            false
        )
        .unwrap()
        .ids,
        vec![16, 17]
    );
    assert_eq!(pick_cpus(&topology, &free, 12, KindPolicy::Require(CpuKind::Efficiency), true).unwrap_err().to_string(), "needs 12 CPUs of one kind: 4 performance threads free (2 cores), 8 efficiency free but the job is asked for efficiency");
}

#[test]
fn efficiency_cpus_do_not_need_siblings() {
    let mut topology = CpuTopology::parse(
        Some("2"),
        Some("0-1"),
        &[
            CpuFacts {
                id: 0,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
            CpuFacts {
                id: 1,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
            CpuFacts {
                id: 2,
                core_id: Some("1"),
                thread_siblings_list: Some("2"),
            },
        ],
    )
    .unwrap();
    topology.source = crate::CpuTopologySource::Sysfs;
    assert_eq!(
        pick_cpus(
            &topology,
            &[0].into_iter().collect(),
            1,
            KindPolicy::Require(CpuKind::Efficiency),
            false
        )
        .unwrap()
        .ids,
        vec![0]
    );
}

#[test]
fn efficiency_and_legacy_any() {
    let topology = hybrid_topology();
    let free: CpuSet = (0..32).collect();
    assert_eq!(
        pick_cpus(
            &topology,
            &free,
            8,
            KindPolicy::Require(CpuKind::Efficiency),
            false
        )
        .unwrap()
        .ids,
        (16..24).collect::<Vec<_>>()
    );
    let fragmented: CpuSet = [0, 1, 3, 7, 8, 9, 10, 16].into_iter().collect();
    let legacy = crate::pinning::pick_cpus(&fragmented.iter().copied().collect::<Vec<_>>(), 4);
    assert_eq!(
        pick_cpus(&topology, &fragmented, 4, KindPolicy::Any, true)
            .unwrap()
            .ids,
        legacy
    );
    assert_eq!(
        pick_cpus(&topology, &fragmented, 9, KindPolicy::Any, true)
            .unwrap_err()
            .to_string(),
        "needs 9 CPUs: 8 free"
    );
    assert!(pick_cpus(&topology, &fragmented, 0, KindPolicy::Any, false)
        .unwrap()
        .ids
        .is_empty());
    let fallback = CpuTopology {
        source: crate::CpuTopologySource::Unknown,
        cpus: (0..8)
            .map(|id| crate::CpuTopologyEntry {
                id,
                kind: CpuKind::Performance,
                core_id: id,
                siblings: vec![id],
            })
            .collect(),
    };
    let free: CpuSet = (0..8).collect();
    for policy in [
        KindPolicy::Require(CpuKind::Performance),
        KindPolicy::Prefer(CpuKind::Efficiency),
        KindPolicy::Any,
    ] {
        let picked = pick_cpus(&fallback, &free, 7, policy, false).unwrap();
        assert_eq!(picked.ids, (0..7).collect::<Vec<_>>());
        assert_eq!(picked.rounded_from, None);
    }
}
