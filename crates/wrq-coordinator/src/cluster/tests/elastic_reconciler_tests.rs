use crate::{
    cloud_provider::{CloudInstance, CloudInstanceStatus, CloudProvider},
    elastic_reconciler::{ElasticReconcileEvent, ElasticReconciler},
    enrollment::{ElasticHostPhase, VerifiedInstance},
    pool_config::ElasticGroupConfig,
    Coordinator, Job, Source, SqliteStore,
};
use anyhow::{bail, Result};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Pool, PoolHost, PoolJob};
use wrq_runner::Phase;

#[derive(Default)]
struct FakeProviderState {
    instances: BTreeMap<String, CloudInstanceStatus>,
    next_id: u32,
    list_calls: usize,
    create_calls: Vec<u32>,
    delete_calls: Vec<Vec<String>>,
    fail_list: bool,
    fail_create: bool,
    fail_delete: bool,
    panic_once_list: bool,
}

#[derive(Clone, Default)]
struct FakeCloudProvider {
    state: Arc<Mutex<FakeProviderState>>,
}

impl FakeCloudProvider {
    fn seed(&self, name: &str, status: CloudInstanceStatus) {
        self.state
            .lock()
            .unwrap()
            .instances
            .insert(name.to_owned(), status);
    }

    fn create_calls(&self) -> Vec<u32> {
        self.state.lock().unwrap().create_calls.clone()
    }

    fn delete_calls(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap().delete_calls.clone()
    }

    fn live_names(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .instances
            .iter()
            .filter(|(_, s)| s.is_live())
            .map(|(n, _)| n.clone())
            .collect()
    }
}

impl CloudProvider for FakeCloudProvider {
    fn list(&self, _group: &ElasticGroupConfig) -> Result<Vec<CloudInstance>> {
        let mut st = self.state.lock().unwrap();
        st.list_calls += 1;
        if st.panic_once_list {
            st.panic_once_list = false;
            drop(st);
            panic!("injected background thread panic");
        }
        if st.fail_list {
            bail!("injected list failure");
        }
        Ok(st
            .instances
            .iter()
            .map(|(name, &status)| CloudInstance {
                name: name.clone(),
                status,
            })
            .collect())
    }

    fn create(&self, group: &ElasticGroupConfig, desired_size: u32) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.fail_create {
            bail!("injected create failure");
        }
        anyhow::ensure!(desired_size <= group.max_hosts, "exceeds max_hosts");
        st.create_calls.push(desired_size);
        let live = st.instances.values().filter(|s| s.is_live()).count() as u32;
        for _ in live..desired_size {
            st.next_id += 1;
            let name = format!("vm-{}", st.next_id);
            st.instances.insert(name, CloudInstanceStatus::Running);
        }
        Ok(())
    }

    fn delete(&self, _group: &ElasticGroupConfig, instances: &[String]) -> Result<()> {
        let mut st = self.state.lock().unwrap();
        if st.fail_delete {
            bail!("injected delete failure");
        }
        st.delete_calls.push(instances.to_vec());
        for name in instances {
            st.instances.remove(name);
        }
        Ok(())
    }
}

fn host_config_4cpu_8g() -> HostConfig {
    HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n")
        .unwrap()
}

fn test_group(min_hosts: u32, max_hosts: u32, max_hours: u32) -> ElasticGroupConfig {
    ElasticGroupConfig {
        name: "gcp-small".into(),
        provider: "fake".into(),
        project: "proj".into(),
        zone: "europe-west4-a".into(),
        zones: vec!["europe-west4-a".into()],
        instance_group: "mig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: host_config_4cpu_8g(),
        kinds: vec![JobKind::Container],
        min_hosts,
        max_hosts,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: max_hours,
        credentials_file: None,
    }
}

fn open_pool_coord(dir: &TempDir, group: ElasticGroupConfig) -> Coordinator<SqliteStore> {
    let static_host = PoolHost {
        name: "pve".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: wrq_core::Ledger::new(host_config_4cpu_8g()),
        volumes: BTreeSet::new(),
        available: false,
    };
    let pool = Pool::new(vec![static_host], 100).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Coordinator::open_pool(store, dir.path().to_path_buf(), pool, 30_000).unwrap();
    let group_name = group.name.clone();
    coord.set_elastic_groups(vec![group]);
    coord.set_live_elastic_groups(BTreeSet::from([group_name]));
    coord
}

fn enroll_vm(coord: &mut Coordinator<SqliteStore>, group: &ElasticGroupConfig, host: &str) {
    let mut seed = [0u8; 32];
    for (i, b) in host.bytes().take(32).enumerate() {
        seed[i] = b;
    }
    let key = SecretKey::from_bytes(&seed);
    let verified = VerifiedInstance {
        provider: group.provider.clone(),
        project_id: group.project.clone(),
        zone: group.zone.clone(),
        instance_name: host.to_owned(),
    };
    let record = coord
        .state
        .enrolled_hosts
        .enroll(&[group.clone()], &verified, key.public(), 100)
        .unwrap();
    let pool = coord.state.pool.as_mut().unwrap();
    pool.hosts.insert(
        host.to_owned(),
        PoolHost {
            name: host.to_owned(),
            context: format!("iroh://{host}"),
            container: "wrq-runner".into(),
            platform: record.platform,
            kinds: record.kinds,
            accept: None,
            ledger: wrq_core::Ledger::new(record.host_config),
            volumes: BTreeSet::new(),
            available: true,
        },
    );
}

fn submit_container_job(coord: &mut Coordinator<SqliteStore>, id: &str, now_ms: u64) -> String {
    let pool_job = PoolJob {
        request: JobRequest {
            id: JobId::new(id),
            kind: JobKind::Container,
            size: None,
            cpus: Some(2),
            memory_mib: Some(2048),
            priority: None,
        },
        name: Some(id.into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: BTreeSet::new(),
        pinned: None,
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    };
    coord.state.pool.as_mut().unwrap().submit(pool_job).unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id": id,
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: Some("main".into()),
            repository: None,
            owner: None,
        },
        "name": id,
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": Phase::Queued,
        "outcome": null,
        "submitted_ms": now_ms,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0
    }))
    .unwrap();
    coord.state.jobs.insert(id.to_owned(), job);
    id.to_owned()
}

#[test]
fn burst_scales_out_runs_job_drains_deletes_and_returns_to_min_hosts() {
    let dir = TempDir::new().unwrap();
    let group = test_group(0, 2, 24);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();
    let mut reconciler = ElasticReconciler::default();
    assert!(reconciler
        .reconcile_if_due(&mut coord, None, 1_000)
        .is_empty());
    reconciler.register_provider("fake", Arc::new(fake.clone()));
    assert!(reconciler.has_providers());
    assert_eq!(
        reconciler.live_group_names(&[group.clone()]),
        BTreeSet::from(["gcp-small".to_owned()])
    );

    // Submit waiting container job at t=10s; before scale_out_after_secs (60s) no scale-out.
    let job_id = submit_container_job(&mut coord, "burst-job", 10_000);
    let ev = reconciler.reconcile_now(&mut coord, None, 40_000);
    assert!(ev.is_empty());
    assert!(fake.create_calls().is_empty());
    assert!(!coord.state.elastic_targets[0].dry_run);

    // At t=80s (waited 70s >= 60s), reconciler scales out to 1 instance.
    let ev = reconciler.reconcile_now(&mut coord, None, 80_000);
    assert_eq!(
        ev,
        vec![ElasticReconcileEvent::ScaledOut {
            group: "gcp-small".into(),
            desired_size: 1,
        }]
    );
    assert_eq!(fake.create_calls(), vec![1]);
    assert_eq!(fake.live_names(), vec!["vm-1".to_owned()]);

    // While vm-1 is booting (not enrolled yet), another tick must NOT double-scale.
    let ev = reconciler.reconcile_now(&mut coord, None, 90_000);
    assert!(ev.is_empty());
    assert_eq!(fake.create_calls(), vec![1]);

    // vm-1 enrolls and runs the container job via real pool admission.
    enroll_vm(&mut coord, &group, "vm-1");
    let admitted = coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .expect("admit onto vm-1");
    assert_eq!(admitted.host, "vm-1");
    coord.state.jobs.get_mut(&job_id).unwrap().host = Some("vm-1".into());
    coord.state.jobs.get_mut(&job_id).unwrap().phase = Phase::Running;

    // While running, vm-1 is active (not idle) and never drained.
    let ev = reconciler.reconcile_now(&mut coord, None, 100_000);
    assert!(ev.is_empty());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-1"].effective_phase(),
        ElasticHostPhase::Serving
    );

    // Job finishes at t=200s; vm-1 becomes idle.
    assert!(coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .finish(&JobId::new(&job_id)));
    coord.state.jobs.get_mut(&job_id).unwrap().phase = Phase::Ended;
    let ev = reconciler.reconcile_now(&mut coord, None, 200_000);
    assert!(ev.is_empty());

    // After idle_secs (300s) at t=510s, vm-1 transitions to Draining.
    let ev = reconciler.reconcile_now(&mut coord, None, 510_000);
    assert_eq!(
        ev,
        vec![ElasticReconcileEvent::DrainedHost {
            group: "gcp-small".into(),
            host: "vm-1".into(),
        }]
    );
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-1"].effective_phase(),
        ElasticHostPhase::Draining
    );

    // Next pass marks vm-1 Removable, deletes exact instance via deleteInstances, and departs it.
    let ev = reconciler.reconcile_now(&mut coord, None, 520_000);
    assert_eq!(
        ev,
        vec![
            ElasticReconcileEvent::MarkedRemovable {
                group: "gcp-small".into(),
                host: "vm-1".into(),
            },
            ElasticReconcileEvent::DeletedInstances {
                group: "gcp-small".into(),
                instances: vec!["vm-1".into()],
            },
            ElasticReconcileEvent::DepartedHost {
                group: "gcp-small".into(),
                host: "vm-1".into(),
            },
        ]
    );
    assert_eq!(fake.delete_calls(), vec![vec!["vm-1".to_owned()]]);
    assert!(fake.live_names().is_empty());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-1"].effective_phase(),
        ElasticHostPhase::Departed
    );
}

#[test]
fn draining_host_with_active_work_is_never_deleted_and_undrains_when_demand_returns() {
    let dir = TempDir::new().unwrap();
    let group = test_group(0, 2, 24);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();
    fake.seed("vm-busy", CloudInstanceStatus::Running);
    enroll_vm(&mut coord, &group, "vm-busy");

    // Start a job on vm-busy and manually put it into Draining.
    let job_id = submit_container_job(&mut coord, "active-job", 1_000);
    let admitted = coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .expect("admit onto vm-busy");
    assert_eq!(admitted.host, "vm-busy");
    coord.state.jobs.get_mut(&job_id).unwrap().host = Some("vm-busy".into());
    coord.state.jobs.get_mut(&job_id).unwrap().phase = Phase::Running;
    coord.start_drain_host(None, "vm-busy").unwrap();

    let mut reconciler = ElasticReconciler::default();
    assert!(reconciler
        .reconcile_if_due(&mut coord, None, 1_000)
        .is_empty());
    reconciler.register_provider("fake", Arc::new(fake.clone()));

    // Reconcile must NOT mark vm-busy removable or call delete while job is active.
    let ev = reconciler.reconcile_now(&mut coord, None, 10_000);
    assert!(ev.is_empty());
    assert!(fake.delete_calls().is_empty());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-busy"].effective_phase(),
        ElasticHostPhase::Draining
    );

    // New waiting demand arrives and ages past scale_out_after_secs -> cancel drain instead of create.
    let _job2 = submit_container_job(&mut coord, "new-demand", 10_000);
    let ev = reconciler.reconcile_now(&mut coord, None, 80_000);
    assert_eq!(
        ev,
        vec![ElasticReconcileEvent::CancelledDrain {
            group: "gcp-small".into(),
            host: "vm-busy".into(),
        }]
    );
    assert!(fake.create_calls().is_empty());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-busy"].effective_phase(),
        ElasticHostPhase::Serving
    );
}

#[test]
fn startup_list_reconciliation_handles_missing_removable_lost_and_orphan_instances() {
    let dir = TempDir::new().unwrap();
    let group = test_group(0, 4, 24);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();

    // vm-gone: Serving in coordinator, vanished from cloud (preempted while coordinator was down).
    enroll_vm(&mut coord, &group, "vm-gone");
    // vm-rem: Removable in coordinator, still running in cloud -> must be deleted & departed.
    enroll_vm(&mut coord, &group, "vm-rem");
    coord.start_drain_host(None, "vm-rem").unwrap();
    assert!(coord.try_mark_host_removable(None, "vm-rem").unwrap());
    fake.seed("vm-rem", CloudInstanceStatus::Running);
    // vm-lost: Lost in coordinator, still running in cloud -> must be deleted & departed.
    enroll_vm(&mut coord, &group, "vm-lost");
    coord.mark_host_lost(None, "vm-lost").unwrap();
    fake.seed("vm-lost", CloudInstanceStatus::Running);
    // vm-lost-gone: Lost in coordinator, already absent from cloud -> departed immediately.
    enroll_vm(&mut coord, &group, "vm-lost-gone");
    coord.mark_host_lost(None, "vm-lost-gone").unwrap();
    // vm-rem-gone: Removable in coordinator, already absent from cloud -> departed immediately.
    enroll_vm(&mut coord, &group, "vm-rem-gone");
    coord.start_drain_host(None, "vm-rem-gone").unwrap();
    assert!(coord.try_mark_host_removable(None, "vm-rem-gone").unwrap());
    // vm-orphan: Departed in coordinator, still running in cloud -> reaped without double-depart.
    enroll_vm(&mut coord, &group, "vm-orphan");
    coord.mark_host_lost(None, "vm-orphan").unwrap();
    coord.depart_enrolled_host(None, "vm-orphan").unwrap();
    fake.seed("vm-orphan", CloudInstanceStatus::Running);
    // vm-booting: Unknown to coordinator, booting in cloud -> left alone.
    fake.seed("vm-booting", CloudInstanceStatus::Booting);

    let mut reconciler = ElasticReconciler::default();
    assert!(reconciler
        .reconcile_if_due(&mut coord, None, 1_000)
        .is_empty());
    reconciler.register_provider("fake", Arc::new(fake.clone()));

    let ev = reconciler.reconcile_if_due(&mut coord, None, 1_000);
    assert!(ev.contains(&ElasticReconcileEvent::MarkedLost {
        group: "gcp-small".into(),
        host: "vm-gone".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-gone".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-rem".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-lost".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-lost-gone".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-rem-gone".into(),
    }));
    let deleted: Vec<String> = fake.delete_calls().into_iter().flatten().collect();
    assert!(deleted.contains(&"vm-rem".to_owned()));
    assert!(deleted.contains(&"vm-lost".to_owned()));
    assert!(deleted.contains(&"vm-orphan".to_owned()));
    // Unknown booting instance was not deleted.
    assert_eq!(fake.live_names(), vec!["vm-booting".to_owned()]);

    // Throttled immediately after startup reconcile; runs again after interval_ms.
    assert!(reconciler
        .reconcile_if_due(&mut coord, None, 5_000)
        .is_empty());
    let _ = reconciler.reconcile_if_due(&mut coord, None, 15_000);
    assert_eq!(fake.state.lock().unwrap().list_calls, 2);
}

#[test]
fn provider_errors_and_spending_cap_are_handled_safely() {
    let dir = TempDir::new().unwrap();
    // max_host_hours_per_day = 0 -> spending cap immediately reached, never scales out.
    let group = test_group(0, 2, 0);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();
    let mut reconciler = ElasticReconciler::default();
    assert!(reconciler
        .reconcile_if_due(&mut coord, None, 1_000)
        .is_empty());
    reconciler.register_provider("fake", Arc::new(fake.clone()));

    let _ = submit_container_job(&mut coord, "capped-job", 1_000);
    let ev = reconciler.reconcile_now(&mut coord, None, 100_000);
    assert!(ev.is_empty());
    assert!(fake.create_calls().is_empty());

    // Injected list error during startup reconcile produces ProviderError.
    fake.state.lock().unwrap().fail_list = true;
    let ev = reconciler.reconcile_startup(&mut coord, None, 105_000);
    assert!(matches!(
        ev.as_slice(),
        [ElasticReconcileEvent::ProviderError { action: "list", .. }]
    ));

    // Injected list error produces ProviderError without panicking.
    let ev = reconciler.reconcile_now(&mut coord, None, 110_000);
    assert!(matches!(
        ev.as_slice(),
        [ElasticReconcileEvent::ProviderError { action: "list", .. }]
    ));

    // Injected delete error leaves Removable host intact for retry (both startup and periodic).
    fake.state.lock().unwrap().fail_list = false;
    fake.state.lock().unwrap().fail_delete = true;
    enroll_vm(&mut coord, &group, "vm-retry");
    coord.start_drain_host(None, "vm-retry").unwrap();
    assert!(coord.try_mark_host_removable(None, "vm-retry").unwrap());
    fake.seed("vm-retry", CloudInstanceStatus::Running);
    let ev = reconciler.reconcile_startup(&mut coord, None, 115_000);
    assert!(matches!(
        ev.as_slice(),
        [ElasticReconcileEvent::ProviderError {
            action: "delete",
            ..
        }]
    ));
    let ev = reconciler.reconcile_now(&mut coord, None, 120_000);
    assert!(matches!(
        ev.as_slice(),
        [ElasticReconcileEvent::ProviderError {
            action: "delete",
            ..
        }]
    ));
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-retry"].effective_phase(),
        ElasticHostPhase::Removable
    );

    // Periodic delete_removable_and_lost handles Lost in cloud, Lost absent, and Removable absent.
    fake.state.lock().unwrap().fail_delete = false;
    enroll_vm(&mut coord, &group, "vm-lost-live");
    coord.mark_host_lost(None, "vm-lost-live").unwrap();
    fake.seed("vm-lost-live", CloudInstanceStatus::Running);
    enroll_vm(&mut coord, &group, "vm-lost-abs");
    coord.mark_host_lost(None, "vm-lost-abs").unwrap();
    enroll_vm(&mut coord, &group, "vm-rem-abs");
    coord.start_drain_host(None, "vm-rem-abs").unwrap();
    assert!(coord.try_mark_host_removable(None, "vm-rem-abs").unwrap());
    let ev = reconciler.reconcile_now(&mut coord, None, 130_000);
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-retry".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-lost-live".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-lost-abs".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-rem-abs".into(),
    }));
}

#[test]
fn for_groups_attaches_gce_provider_only_for_gce_groups() {
    let gce_group = ElasticGroupConfig {
        provider: "gce".into(),
        credentials_file: Some(PathBuf::from("/run/secrets/sa.json")),
        ..test_group(0, 2, 24)
    };
    let gce_dry_run = ElasticGroupConfig {
        name: "gcp-dry".into(),
        provider: "gce".into(),
        credentials_file: None,
        ..test_group(0, 2, 24)
    };
    let fake_group = test_group(0, 2, 24);
    let rec = ElasticReconciler::for_groups(&[
        gce_group.clone(),
        gce_dry_run.clone(),
        fake_group.clone(),
    ]);
    assert!(rec.has_providers());
    assert_eq!(
        rec.live_group_names(&[gce_group, gce_dry_run, fake_group]),
        BTreeSet::from(["gcp-small".to_owned()])
    );

    let none = ElasticReconciler::for_groups(&[test_group(0, 2, 24)]);
    assert!(!none.has_providers());
}

#[test]
fn periodic_reconcile_handles_preemption_cancel_before_delete_cap_shrink_and_resize_guard() {
    let dir = TempDir::new().unwrap();
    let group = test_group(0, 2, 24);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();
    let mut reconciler = ElasticReconciler::new();
    reconciler.register_provider("fake", Arc::new(fake.clone()));

    // 1. Warm idle Draining host must be undrained (NOT deleted) when demand returns.
    enroll_vm(&mut coord, &group, "vm-warm");
    fake.seed("vm-warm", CloudInstanceStatus::Running);
    coord.start_drain_host(None, "vm-warm").unwrap();
    let _ = submit_container_job(&mut coord, "returned-demand", 1_000);
    let ev = reconciler.reconcile_now(&mut coord, None, 80_000);
    assert!(ev.contains(&ElasticReconcileEvent::CancelledDrain {
        group: "gcp-small".into(),
        host: "vm-warm".into(),
    }));
    assert!(fake.delete_calls().is_empty());
    assert!(fake.create_calls().is_empty());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-warm"].effective_phase(),
        ElasticHostPhase::Serving
    );

    // 2. Terminated Serving host in periodic reconcile is marked Lost and passed to deleteInstances.
    fake.seed("vm-warm", CloudInstanceStatus::Terminated);
    let ev = reconciler.reconcile_now(&mut coord, None, 90_000);
    assert!(ev.contains(&ElasticReconcileEvent::MarkedLost {
        group: "gcp-small".into(),
        host: "vm-warm".into(),
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DeletedInstances {
        group: "gcp-small".into(),
        instances: vec!["vm-warm".into()],
    }));
    assert!(ev.contains(&ElasticReconcileEvent::DepartedHost {
        group: "gcp-small".into(),
        host: "vm-warm".into(),
    }));
    // No resize issued in the same tick as deleteInstances.
    assert!(fake.create_calls().is_empty());

    // 3. Resize guard: when MIG already has 2 Stopping/Unknown instances, desired=1 must NOT shrink.
    fake.seed("vm-stop-1", CloudInstanceStatus::Stopping);
    fake.seed("vm-stop-2", CloudInstanceStatus::Unknown);
    let _ = reconciler.reconcile_now(&mut coord, None, 100_000);
    assert!(fake.create_calls().is_empty());

    // 4. Cap shrink (max_hosts lowered below serving_hosts) drains even non-idle/recently-idle hosts.
    let mut cap_group = test_group(0, 1, 24);
    cap_group.idle_secs = 3600;
    coord.set_elastic_groups(vec![cap_group.clone()]);
    enroll_vm(&mut coord, &cap_group, "vm-cap-1");
    enroll_vm(&mut coord, &cap_group, "vm-cap-2");
    fake.seed("vm-cap-1", CloudInstanceStatus::Running);
    fake.seed("vm-cap-2", CloudInstanceStatus::Running);
    let ev = reconciler.reconcile_now(&mut coord, None, 110_000);
    assert!(ev
        .iter()
        .any(|e| matches!(e, ElasticReconcileEvent::DrainedHost { .. })));
}

#[test]
fn startup_retries_after_initial_list_failure_and_poll_async_runs_nonblocking() {
    let dir = TempDir::new().unwrap();
    let group = test_group(0, 2, 24);
    let mut coord = open_pool_coord(&dir, group.clone());
    let fake = FakeCloudProvider::default();
    let mut reconciler = ElasticReconciler::new();
    reconciler.register_provider("fake", Arc::new(fake.clone()));

    // Fail initial list -> startup must retry on next due tick (including backward clock jump).
    fake.state.lock().unwrap().fail_list = true;
    let ev = reconciler.reconcile_if_due(&mut coord, None, 20_000);
    assert!(matches!(
        ev.as_slice(),
        [ElasticReconcileEvent::ProviderError { action: "list", .. }]
    ));
    // Backward clock jump (10_000 < 20_000) triggers immediate retry instead of freezing.
    fake.state.lock().unwrap().fail_list = false;
    enroll_vm(&mut coord, &group, "vm-orphan-start");
    coord.mark_host_lost(None, "vm-orphan-start").unwrap();
    fake.seed("vm-orphan-start", CloudInstanceStatus::Running);
    let ev = reconciler.reconcile_if_due(&mut coord, None, 10_000);
    assert!(ev.contains(&ElasticReconcileEvent::DeletedInstances {
        group: "gcp-small".into(),
        instances: vec!["vm-orphan-start".into()],
    }));

    // Exercise non-blocking poll_async end-to-end: startup list + periodic scale-out + delete.
    let mut async_rec = ElasticReconciler::new();
    assert!(async_rec.poll_async(&mut coord, None, 1_000).is_empty());
    async_rec.register_provider("fake", Arc::new(fake.clone()));
    let _ = submit_container_job(&mut coord, "async-job", 1_000);

    // Kick off startup list on background thread.
    let _ = async_rec.poll_async(&mut coord, None, 100_000);
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(50));
    let _ = async_rec.poll_async(&mut coord, None, 100_100);

    // Kick off periodic list -> triggers background create(1).
    let mut scaled = false;
    let mut t = 120_000;
    for _ in 0..20 {
        let ev = async_rec.poll_async(&mut coord, None, t);
        if ev.iter().any(|e| {
            matches!(
                e,
                ElasticReconcileEvent::ScaledOut {
                    desired_size: 1,
                    ..
                }
            )
        }) {
            scaled = true;
            break;
        }
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(15));
        t += 1_000;
    }
    assert!(scaled, "poll_async must complete background scale-out");

    // Exercise background delete reply path via Lost instance.
    enroll_vm(&mut coord, &group, "vm-async-del");
    coord.mark_host_lost(None, "vm-async-del").unwrap();
    fake.seed("vm-async-del", CloudInstanceStatus::Running);
    let mut deleted = false;
    t += 20_000;
    for _ in 0..20 {
        let ev = async_rec.poll_async(&mut coord, None, t);
        if ev.iter().any(|e| {
            matches!(
                e,
                ElasticReconcileEvent::DeletedInstances { instances, .. }
                    if instances.contains(&"vm-async-del".to_owned())
            )
        }) {
            deleted = true;
            break;
        }
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(15));
        t += 1_000;
    }
    assert!(deleted, "poll_async must complete background delete");

    // Verify BackgroundIo recovers cleanly after a panicking provider kills the background thread.
    fake.state.lock().unwrap().panic_once_list = true;
    t += 20_000;
    let _ = async_rec.poll_async(&mut coord, None, t);
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(50));
    // First poll detects Disconnected and clears in_flight + io; next due poll respawns cleanly.
    let _ = async_rec.poll_async(&mut coord, None, t + 100);
    let calls_before = fake.state.lock().unwrap().list_calls;
    let _ = async_rec.poll_async(&mut coord, None, t + 20_000);
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(50));
    let _ = async_rec.poll_async(&mut coord, None, t + 20_100);
    assert!(
        fake.state.lock().unwrap().list_calls > calls_before,
        "poll_async must respawn background thread after disconnect"
    );
}
