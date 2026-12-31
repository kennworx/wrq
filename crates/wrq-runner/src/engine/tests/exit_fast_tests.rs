use crate::{Outcome, RunRequest, Runner, RunnerConfig};
use std::{fs, sync::mpsc, time::Duration};

struct Fixture {
    runner: Runner,
    fake: crate::MockEngineGuard,
    _dir: tempfile::TempDir,
    wake: mpsc::Receiver<()>,
}

impl Fixture {
    fn new(compose: &str) -> Self {
        let fake = crate::MockEngine::install();
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        fs::write(dir.path().join("compose.yml"), compose).unwrap();
        let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
        let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
        let (send, wake) = mpsc::channel();
        runner.set_exit_wake(send);
        runner
            .start(RunRequest {
                id: "probe",
                tree: dir.path(),
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        Self {
            runner,
            fake,
            _dir: dir,
            wake,
        }
    }

    fn noted(&self) {
        self.wake.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}

#[test]
fn note_settles_without_waiting_for_a_blocked_round() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };
    let fixture = Fixture::new(
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    );
    fixture.noted();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let blocked_once = AtomicBool::new(false);
    fixture.fake.on_call(move |_, op| {
        if op.starts_with("list_containers") && !blocked_once.swap(true, Ordering::SeqCst) {
            let _ = entered_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2));
        }
        None
    });
    let round = fixture.runner.round();
    std::thread::scope(|scope| {
        let round = &round;
        let runner = &fixture.runner;
        let blocked = scope.spawn(move || runner.inspect_in("probe", round, false));
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (send, receive) = mpsc::channel();
        let polling = scope.spawn(move || send.send(runner.poll_in("probe", round)).unwrap());
        let result = receive.recv_timeout(Duration::from_secs(2));
        let _ = release_tx.send(());
        blocked.join().unwrap().unwrap();
        polling.join().unwrap();
        let first = result.unwrap().unwrap();
        assert_eq!(first.outcome, Some(Outcome::Passed));
        let repeated = runner.poll_in("probe", round).unwrap();
        assert_eq!(repeated.ended_ms, first.ended_ms);
        assert_eq!(repeated.outcome, first.outcome);
    });
}

#[test]
fn failed_note_inspection_falls_back_to_round() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fixture = Fixture::new(
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 7']\n",
    );
    fixture.noted();
    let failed_once = AtomicBool::new(false);
    fixture.fake.on_call(move |_, op| {
        if op.starts_with("inspect ") && !failed_once.swap(true, Ordering::SeqCst) {
            return Some(Err(std::io::Error::other("daemon unavailable")));
        }
        None
    });
    assert_eq!(
        fixture.runner.poll("probe").unwrap().outcome,
        Some(Outcome::Failed(7))
    );
}

// r[verify jobs.container-exit]
#[test]
fn note_uses_the_inspected_exit_code() {
    let fixture = Fixture::new(
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 7']\n",
    );
    fixture.noted();
    assert_eq!(
        fixture.runner.poll("probe").unwrap().outcome,
        Some(Outcome::Failed(7))
    );
}

#[test]
fn a_note_for_a_running_container_does_not_settle_it() {
    let fixture =
        Fixture::new("services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '300']\n");
    let id = fixture.runner.inspect("probe").unwrap().remove(0).id;
    fixture.runner.exit_notes().note(&id, Some(0));
    crate::runner::take_phase_marks();
    let attempt = fixture.runner.poll("probe").unwrap();
    assert_eq!(attempt.phase, crate::Phase::Running);
    assert!(crate::runner::take_phase_marks()
        .iter()
        .any(|(name, _)| *name == "round_list_begin"));
    assert_eq!(
        fixture.runner.cancel("probe").unwrap().outcome,
        Some(Outcome::Cancelled)
    );
}

// r[verify jobs.container-oom]
#[test]
fn noted_kernel_oom_remains_oom() {
    let fixture =
        Fixture::new("services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '300']\n");
    let id = fixture.runner.inspect("probe").unwrap().remove(0).id;
    fixture.fake.kill_for_memory(&id);
    fixture.noted();
    crate::runner::take_phase_marks();
    let attempt = fixture.runner.poll("probe").unwrap();
    assert_eq!(attempt.outcome, Some(Outcome::Oom));
    assert!(!crate::runner::take_phase_marks()
        .iter()
        .any(|(name, _)| *name == "round_list_begin"));
}

#[test]
fn sidecar_note_keeps_round_and_settlement_is_idempotent() {
    let fixture = Fixture::new("services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '300']\n");
    fixture.noted();
    crate::runner::take_phase_marks();
    let first = fixture.runner.poll("probe").unwrap();
    assert_eq!(first.outcome, Some(Outcome::Passed));
    assert!(crate::runner::take_phase_marks()
        .iter()
        .any(|(name, _)| *name == "round_list_begin"));
    let second = fixture.runner.poll("probe").unwrap();
    assert_eq!(second.outcome, first.outcome);
    assert_eq!(second.ended_ms, first.ended_ms);
}

#[test]
fn removed_noted_container_falls_back_to_round() {
    let fixture = Fixture::new(
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    );
    fixture.noted();
    let id = fixture.runner.inspect("probe").unwrap().remove(0).id;
    assert_eq!(fixture.fake.docker(&["rm", "--force", &id]).code, 0);
    crate::runner::take_phase_marks();
    let attempt = fixture.runner.poll("probe").unwrap();
    assert!(matches!(attempt.outcome, Some(Outcome::Error(_))));
    assert!(crate::runner::take_phase_marks()
        .iter()
        .any(|(name, _)| *name == "round_list_begin"));
}
