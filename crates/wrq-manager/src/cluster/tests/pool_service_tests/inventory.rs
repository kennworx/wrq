use crate::{
    pool_service::{refresh, settle_task, tick, Tasks},
    runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
    Manager, SqliteStore,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

struct Disconnected;

impl RunnerClient for Disconnected {
    fn disconnected(&self) -> bool {
        true
    }
    fn call(&self, _: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        anyhow::bail!("no answer")
    }
}

struct Runner(Arc<AtomicBool>);

impl RunnerClient for Runner {
    fn inventory_changes(&self) -> Option<Arc<AtomicBool>> {
        Some(self.0.clone())
    }

    fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        let mut reply = RunnerReply {
            host: Some("0".into()),
            instance: Some("runner".into()),
            ..Default::default()
        };
        match request.verb.as_str() {
            "runner-info" => reply.disk = vec![super::fake_disk(60)],
            "runner-retain" => (),
            verb => anyhow::bail!("unexpected call {verb}"),
        }
        Ok(reply)
    }
}

fn fixture(root: &std::path::Path) -> (Manager<SqliteStore>, Runners, Arc<AtomicBool>) {
    let coordinator = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let changed = Arc::new(AtomicBool::new(true));
    let runner: Arc<dyn RunnerClient> = Arc::new(Runner(changed.clone()));
    (coordinator, Runners::from([("0".into(), runner)]), changed)
}

fn reconcile(manager: &mut Manager<SqliteStore>, remotes: &Runners, now: u64) -> bool {
    let mut tasks = Tasks::new();
    refresh(manager, remotes, &mut tasks).unwrap();
    let queried = tasks.contains_key("@0");
    for (id, task) in tasks {
        settle_task(manager, &id, task.join().unwrap(), now).unwrap();
    }
    queried
}

#[tokio::test(start_paused = true)]
async fn idle_inventory_reconciles_and_retries_changes_during_a_request() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut manager, remotes, changed) = fixture(root.path());
    assert!(reconcile(&mut manager, &remotes, 0));
    for at in [5_000, 10_000] {
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(!reconcile(&mut manager, &remotes, at));
    }
    tokio::time::advance(Duration::from_secs(5)).await;
    assert!(reconcile(&mut manager, &remotes, 15_000));
    let mut tasks = Tasks::new();
    let (send, receive) = mpsc::channel();
    manager.background_wake = Some(send);
    tick(&mut manager, &remotes, &mut tasks, 15_000).unwrap();
    let last = manager.last_sample_refresh_ms;
    for at in [16_000, 17_000] {
        if at == 16_000 {
            changed.store(true, Ordering::Release);
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        tick(&mut manager, &remotes, &mut tasks, at).unwrap();
        if at == 16_000 {
            // A second signal before settlement must survive the first reply.
            changed.store(true, Ordering::Release);
        }
        receive.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(tasks["@0"].is_finished());
        assert_eq!(manager.last_sample_refresh_ms, last);
    }
    tick(&mut manager, &remotes, &mut tasks, 17_001).unwrap();
    assert!(tasks.is_empty());
    assert!(!changed.load(Ordering::Acquire));
}

#[tokio::test(start_paused = true)]
async fn deferred_inventory_blocks_placement_until_the_disk_check_succeeds() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut manager, remotes, _) = fixture(root.path());
    assert!(reconcile(&mut manager, &remotes, 0));
    tokio::time::advance(Duration::from_secs(5)).await;
    assert!(!reconcile(&mut manager, &remotes, 5_000));
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(crate::manager_tests::tla_submission());
    manager.handle(&submit, 5_001).unwrap();
    // A disconnect must not lift the hold before the next disk reading.
    let offline = Runners::from([("0".into(), Arc::new(Disconnected) as Arc<dyn RunnerClient>)]);
    let mut tasks = Tasks::new();
    tick(&mut manager, &offline, &mut tasks, 5_002).unwrap();
    assert_eq!(manager.state.pool.as_ref().unwrap().running_count(), 0);
    let missed = tasks.remove("@0").unwrap().join().unwrap();
    settle_task(&mut manager, "@0", missed, 5_003).unwrap();
    tick(&mut manager, &remotes, &mut tasks, 5_004).unwrap();
    assert!(tasks.is_empty(), "retry waits for the next inventory check");
    assert_eq!(manager.state.pool.as_ref().unwrap().running_count(), 0);
    tokio::time::advance(Duration::from_secs(5)).await;
    refresh(&mut manager, &remotes, &mut tasks).unwrap();
    let mut reply = tasks.remove("@0").unwrap().join().unwrap().unwrap();
    reply.disk = vec![super::fake_disk(5)];
    settle_task(&mut manager, "@0", Ok(reply), 10_005).unwrap();
    tick(&mut manager, &remotes, &mut tasks, 10_006).unwrap();
    assert!(manager.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .disk_short()
        .is_some());
    assert_eq!(manager.state.pool.as_ref().unwrap().running_count(), 0);
}

// r[verify storage.retention-refresh]
#[test]
fn disconnected_runner_defers_retention_until_reconnect_without_blocking_others() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let attempt = super::ended_attempt();
    let mut manager = super::cached_history(root.path(), &attempt);
    manager.state.pool = Some(crate::pool_config_tests::pool(&[
        "linux/amd64",
        "linux/amd64",
    ]));
    let mut remotes =
        Runners::from([("0".into(), Arc::new(Disconnected) as Arc<dyn RunnerClient>)]);
    let mut tasks = Tasks::new();
    refresh(&mut manager, &remotes, &mut tasks).unwrap();
    assert_eq!(tasks.len(), 1);
    assert!(tasks.remove("@0").unwrap().join().unwrap().is_err());

    remotes.insert("1".into(), Arc::new(Runner(Arc::default())));
    refresh(&mut manager, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("$0"));
    assert!(!tasks.contains_key("~job-1"));
    assert!(tasks.remove("$1").unwrap().join().unwrap().is_ok());
    for task in tasks.into_values() {
        let _ = task.join().unwrap();
    }

    let peer = super::HistoryPeer::new();
    peer.1.save_attempt(&attempt).unwrap();
    assert!(peer.cycle(&mut manager));
    assert!(manager.last_retention.contains_key("0"));
}

#[test]
fn disconnected_runner_gets_no_load_polls() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut manager = super::load_aware_pool(root.path());
    let remotes = Runners::from([("0".into(), Arc::new(Disconnected) as Arc<dyn RunnerClient>)]);
    let mut tasks = Tasks::new();
    crate::pool_service::refresh_cpu_load(
        &mut manager,
        &remotes,
        &mut tasks,
        &mut crate::pool_service::LoadPoll::default(),
        wrq_core::UnixMillis::from_millis(1_000),
    );
    assert!(tasks.is_empty());
}

#[tokio::test(start_paused = true)]
async fn short_contact_policy_keeps_five_second_checks_and_hints_are_not_answers() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut manager, remotes, changed) = fixture(root.path());
    let ledger = &mut manager
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    let mut config = ledger.config().clone();
    config.contact.silent_after = Duration::from_secs(10);
    ledger.reload(config);
    assert!(reconcile(&mut manager, &remotes, 0));
    tokio::time::advance(Duration::from_secs(5)).await;
    assert!(reconcile(&mut manager, &remotes, 5_000));
    let mut tasks = Tasks::new();
    tick(&mut manager, &remotes, &mut tasks, 14_000).unwrap();
    tokio::time::advance(Duration::from_secs(10)).await;
    changed.store(true, Ordering::Release);
    tick(&mut manager, &remotes, &mut tasks, 15_000).unwrap();
    assert!(!manager.state.pool.as_ref().unwrap().hosts["0"].available);
    let reply = tasks.remove("@0").unwrap().join().unwrap();
    settle_task(&mut manager, "@0", reply, 15_001).unwrap();
    assert!(manager.state.pool.as_ref().unwrap().hosts["0"].available);
}

#[test]
fn a_panicking_request_wakes_the_manager_with_a_collectible_failure() {
    let (send, receive) = mpsc::channel();
    let task = crate::service::Background::spawn(Some(send), || panic!("runner failed"));
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(task.is_finished());
    assert!(task.join().is_err());
}
