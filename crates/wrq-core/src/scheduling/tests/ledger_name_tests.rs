use crate::{HostConfig, JobId, JobKind, JobRequest, Ledger};

fn request(id: &str) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(1),
        memory_mib: Some(128),
        size: None,
    }
}

#[test]
fn named_request_reaches_allocator_input_and_survives_serialization() {
    let config =
        HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'")
            .unwrap();
    let mut ledger = Ledger::new(config);
    ledger.submit_named(request("id"), Some("gate")).unwrap();
    assert_eq!(ledger.waiting_name(&JobId::new("id")), Some("gate"));
    let saved = serde_norway::to_string(&ledger).unwrap();
    let restored: Ledger = serde_norway::from_str(&saved).unwrap();
    assert_eq!(restored.waiting_name(&JobId::new("id")), Some("gate"));
    let legacy = saved.replace("  name: gate\n", "");
    assert_ne!(saved, legacy, "fixture must remove the name field");
    let mut restored: Ledger = serde_norway::from_str(&legacy).unwrap();
    assert_eq!(restored.waiting_name(&JobId::new("id")), None);
    restored.restore_waiting_name(&JobId::new("id"), "gate");
    restored.restore_waiting_name(&JobId::new("id"), "other");
    restored.restore_waiting_name(&JobId::new("missing"), "other");
    assert_eq!(restored.waiting_name(&JobId::new("id")), Some("gate"));
    let share = restored.admit_next().unwrap().tests_pool.unwrap();
    assert_eq!(share.ids, [0, 1]);
    assert_eq!(share.cpus, 1);
}

#[test]
fn pool_passes_the_name_into_each_host_ledger() {
    let config =
        HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'")
            .unwrap();
    let host = crate::PoolHost {
        name: "host1".into(),
        context: "default".into(),
        container: "runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(config),
        volumes: Default::default(),
        available: true,
    };
    let mut pool = crate::Pool::new(vec![host], 0).unwrap();
    pool.submit(crate::PoolJob {
        source: None,
        request: request("id"),
        name: Some("gate".into()),
        platforms: None,
        volumes: Default::default(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    let saved = serde_norway::to_string(&pool).unwrap();
    let legacy = saved.replace("  name: gate\n", "");
    assert_ne!(saved, legacy);
    let mut restored: crate::Pool = serde_norway::from_str(&legacy).unwrap();
    assert_eq!(
        restored
            .waiting_view(&[])
            .waiting_name("host1", &JobId::new("id")),
        None
    );
    restored.restore_waiting_name(&JobId::new("id"), "gate");
    restored.restore_waiting_name(&JobId::new("id"), "other");
    restored.restore_waiting_name(&JobId::new("missing"), "other");
    assert_eq!(
        restored
            .waiting_view(&[])
            .waiting_name("host1", &JobId::new("id")),
        Some("gate")
    );
}
