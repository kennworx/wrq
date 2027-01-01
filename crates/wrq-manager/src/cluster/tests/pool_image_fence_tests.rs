use super::*;
use crate::runner_transport::RunnerClient;
use anyhow::bail;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

struct Runner {
    root: PathBuf,
    silent: bool,
}

impl RunnerClient for Runner {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        match request.verb.as_str() {
            BIND => assert!(!self.root.join(JOURNAL).exists()),
            RESERVE_BOUND => {
                let fence = PoolFence::load(&self.root)?;
                let entry = &fence.entries[&request.id];
                assert_eq!(entry.epochs.get("one"), request.image_reservation.as_ref());
                assert_eq!(entry.epochs.len(), 1);
                assert!(entry.unconfirmed);
                if self.silent {
                    bail!("reply lost");
                }
            }
            RELEASE_KNOWN => bail!("runner did not confirm release"),
            other => panic!("unexpected {other}"),
        }
        Ok(RunnerReply {
            host: request.expected_host.clone(),
            ..RunnerReply::default()
        })
    }
}

struct Shared(wrq_runner::Runner, crate::runner_service::AttemptLocks);

impl RunnerClient for Shared {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let mut reply = crate::runner_image_fence::with_reservation(
            &self.0,
            &self.1,
            request,
            |_, _| unreachable!(),
        )?;
        reply.host.clone_from(&request.expected_host);
        Ok(reply)
    }
}

#[test]
fn pool_binds_two_runner_instances_on_one_engine() {
    let engine = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let remotes: Runners = ["one", "two"]
        .into_iter()
        .map(|host| {
            let runner = wrq_runner::Runner::new(
                root.path().join(host),
                wrq_runner::RunnerConfig::default(),
            )
            .unwrap();
            (
                host.into(),
                Arc::new(Shared(
                    runner,
                    crate::runner_service::AttemptLocks::default(),
                )) as Arc<dyn RunnerClient>,
            )
        })
        .collect();
    let before = engine.calls();
    let mut fence = PoolFence::load(root.path()).unwrap();
    fence
        .begin("job", remotes.keys().cloned().collect(), &remotes)
        .unwrap();
    progress(&mut fence, root.path(), &remotes);
    assert!(
        fence.call.is_some(),
        "both bindings must succeed before reserve"
    );
    progress(&mut fence, root.path(), &remotes);
    let reopened = PoolFence::load(root.path()).unwrap();
    assert_ne!(
        reopened.token("job", "one").unwrap(),
        reopened.token("job", "two").unwrap()
    );
    assert_eq!(engine.calls(), before);
}

fn progress(fence: &mut PoolFence, root: &Path, remotes: &Runners) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !fence.call.as_ref().unwrap().is_finished() {
        assert!(Instant::now() < deadline, "fake runner did not finish");
        thread::yield_now();
    }
    fence.progress(root, remotes).unwrap();
}

#[test]
fn pool_fence_rejects_a_binding_without_its_host_epochs_on_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    seed_binding(dir.path(), "job", &[("one", "epoch")], false);
    let db = rusqlite::Connection::open(dir.path().join(JOURNAL)).unwrap();
    db.execute("DELETE FROM pool_epoch WHERE attempt='job'", [])
        .unwrap();
    assert!(PoolFence::load(dir.path()).is_err());
}

#[test]
fn deadline_before_binding_does_not_claim_a_reservation_is_held() {
    let error = PoolFence::default().deadline_error("not-bound");
    assert!(error.is::<RetryIntake>());
    assert_eq!(
        error.to_string(),
        "pool image intake deadline reached; retry"
    );
}

#[test]
fn reservation_is_journaled_before_the_call_and_an_unknown_reply_keeps_it() {
    for silent in [true, false] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let root = root.path();
        let runner: Arc<dyn RunnerClient> = Arc::new(Runner {
            root: root.into(),
            silent,
        });
        let remotes = Runners::from([("one".into(), runner)]);
        let mut fence = PoolFence::load(root).unwrap();
        let hosts = BTreeSet::from(["one".into()]);
        assert!(fence.begin("job", hosts.clone(), &Runners::new()).is_err());
        fence.begin("job", hosts.clone(), &remotes).unwrap();
        assert!(fence.begin("job", hosts.clone(), &remotes).is_err());
        progress(&mut fence, root, &remotes);
        assert!(fence.token("job", "one").is_none());
        progress(&mut fence, root, &remotes);
        fence.finish("job");
        let mut reopened = PoolFence::load(root).unwrap();
        assert_eq!(reopened.token("job", "one").is_some(), !silent);
        assert!(reopened.begin("job", hosts, &remotes).is_err());
        let mut tasks = crate::pool_service::Tasks::new();
        let jobs = crate::jobs::Jobs::default();
        let now = Instant::now();
        reopened.release(&jobs, &remotes, &mut tasks, now);
        let result = tasks.remove(RELEASE_TASK).unwrap().join().unwrap();
        assert!(result.is_err());
        reopened.released(root, result).unwrap();
        reopened.release(
            &jobs,
            &remotes,
            &mut tasks,
            now + Duration::from_millis(999),
        );
        assert!(tasks.is_empty());
        reopened.release(&jobs, &remotes, &mut tasks, now + Duration::from_secs(1));
        let result = tasks.remove(RELEASE_TASK).unwrap().join().unwrap();
        reopened.released(root, result).unwrap();
        assert!(PoolFence::load(root).unwrap().entries["job"]
            .epochs
            .contains_key("one"));
    }
}
