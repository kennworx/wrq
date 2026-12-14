use crate::{runner_transport::RunnerReply, Coordinator, SqliteStore};

#[test]
fn runner_info_records_topology_on_its_host() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Coordinator::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let topology = wrq_core::CpuTopology::parse(
        None,
        None,
        &[wrq_core::CpuFacts {
            id: 0,
            core_id: None,
            thread_siblings_list: None,
        }],
    )
    .unwrap();
    let reply = RunnerReply {
        host: Some("0".into()),
        topology: Some(topology.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    assert_eq!(
        coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .topology(),
        Some(&topology)
    );
}
