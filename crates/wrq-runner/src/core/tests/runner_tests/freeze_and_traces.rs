#[test]
fn overload_freeze_recovers_pause() {
    check_freeze_recovery(true);
}

#[test]
fn overload_freeze_recovers_unpause() {
    check_freeze_recovery(false);
}

fn check_freeze_recovery(frozen: bool) {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let job = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let open = || crate::Runner::new(root.clone(), crate::RunnerConfig::default()).unwrap();
    let id = "recover-freeze";
    let runner = open();
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: job.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut ids = runner.inspect(id).unwrap();
    assert_eq!(ids.len(), 2);
    ids.sort_by_key(|c| c.config.labels["com.docker.compose.service"] == "job");
    let verb = if frozen { "pause" } else { "unpause" };
    let status = if frozen { "paused" } else { "running" };
    let mut runner = runner;
    for applied in 0..=ids.len() {
        let mut attempt = runner.set_frozen(id, !frozen).unwrap();
        let recovery_start = crate::runner::now();
        let at = if !frozen && applied == 1 {
            attempt.started_ms = recovery_start - 430_000;
            attempt.overload_freeze.since_ms = Some(recovery_start - 400_000);
            recovery_start - 390_000
        } else {
            recovery_start - 20
        };
        let mut state = serde_json::to_value(attempt).unwrap();
        state["freeze_intent"] = serde_json::json!({
            "frozen": frozen,
            "at": wrq_core::UnixMillis::from_millis(at).to_utc_text().unwrap()
        });
        let updated: crate::Attempt = serde_json::from_value(state).unwrap();
        runner.save(&updated).unwrap();
        for container in &ids[..applied] {
            fake.docker(&[verb, &container.id]);
        }
        drop(runner);
        runner = open();
        let polled = runner.poll(id).unwrap();
        assert_eq!(polled.phase, crate::Phase::Running);
        let clock = polled.overload_freeze;
        assert_eq!(runner.attempt(id).unwrap().frozen, frozen);
        assert!(runner
            .inspect(id)
            .unwrap()
            .iter()
            .all(|c| c.state.status == status));
        if applied != 0 || frozen {
            let recorded = if frozen {
                clock.since_ms
            } else {
                clock.last_unfreeze_ms
            };
            assert!(recorded.is_some());
            if applied == ids.len() {
                assert_eq!(recorded, Some(at));
            } else {
                assert!(recorded.unwrap() >= recovery_start);
            }
        }
        drop(runner);
        runner = open();
        assert_eq!(runner.poll(id).unwrap().overload_freeze, clock);
    }
    let mut attempt = runner.set_frozen(id, false).unwrap();
    let clock = attempt.overload_freeze.clone();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    runner.save(&attempt).unwrap();
    let manual = runner.set_frozen(id, true).unwrap();
    assert!(manual.frozen);
    assert_eq!(manual.overload_freeze, clock);
    assert!(!runner.set_frozen(id, false).unwrap().frozen);
    attempt.expectation = None;
    runner.save(&attempt).unwrap();
    let ended = runner.cancel(id).unwrap();
    assert_eq!(runner.set_frozen(id, true).unwrap(), ended);
}

#[test]
fn overload_freeze_recovers_unpause_after_main_exit() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'until test -f /release; do sleep 0.1; done; exit 0']\n").unwrap();
    let job = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let open = || crate::Runner::new(root.clone(), crate::RunnerConfig::default()).unwrap();
    let id = "exited-after-unpause";
    let runner = open();
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: job.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut attempt = runner.set_frozen(id, true).unwrap();
    let now = crate::runner::now();
    attempt.started_ms = now - 450_000;
    attempt.overload_freeze.since_ms = Some(now - 420_000);
    attempt.freeze_intent = Some(crate::model::FreezeIntent {
        frozen: false,
        at_ms: wrq_core::UnixMillis::from_millis(now - 400_000),
    });
    runner.save(&attempt).unwrap();
    let main = attempt.main_container_id.as_deref().unwrap();
    assert_eq!(fake.docker(&["unpause", main]).code, 0);
    assert_eq!(fake.docker(&["exec", main, "touch", "/release"]).code, 0);
    assert_eq!(fake.docker(&["wait", main]).stdout, b"0\n");
    drop(runner);
    let result = open().poll(id).unwrap();
    assert_eq!(result.outcome, Some(crate::Outcome::Timeout));
    assert_eq!(result.overload_freeze.total_ms, 20_000);
}

#[test]
fn phase_marks_follow_a_fake_container_lifecycle() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let _fake = crate::MockEngine::install();
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n    command: [sh, -c, 'mkdir -p /job/state; echo probe']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\noutputs=['state']\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    runner.set_exit_wake(wake);
    crate::runner::take_phase_marks();
    runner
        .start(RunRequest {
            id: "phase-test",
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
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    let container = runner.inspect("phase-test").unwrap().remove(0);
    assert_eq!(
        runner.exit_notes().peek(&container.id).unwrap().code,
        Some(0)
    );
    let mut all = crate::runner::take_phase_marks();
    runner
        .start(RunRequest {
            id: "other",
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
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    crate::runner::take_phase_marks();
    let round = runner.round();
    assert!(!runner
        .inspect_in("phase-test", &round, true)
        .unwrap()
        .is_empty());
    let first = crate::runner::take_phase_events();
    assert!(first.iter().all(|(id, _, _)| id == "phase-test"));
    assert!(first.iter().any(|(_, name, _)| *name == "round_list_begin"));
    assert!(!runner.inspect_in("other", &round, true).unwrap().is_empty());
    let second = crate::runner::take_phase_events();
    assert!(second.iter().all(|(id, _, _)| id == "other"));
    assert_eq!(
        second.iter().map(|(_, name, _)| *name).collect::<Vec<_>>(),
        ["round_wait_begin", "round_wait_end"]
    );
    assert!(runner
        .inspect_in("missing", &round, true)
        .unwrap()
        .is_empty());
    let fallback = crate::runner::take_phase_events();
    assert!(fallback.iter().all(|(id, _, _)| id == "missing"));
    assert_eq!(
        fallback
            .iter()
            .map(|(_, name, _)| *name)
            .collect::<Vec<_>>(),
        [
            "round_wait_begin",
            "round_wait_end",
            "fallback_inspect_begin",
            "fallback_inspect_end"
        ]
    );
    let ended = runner.poll("phase-test").unwrap().end.unwrap();
    assert_eq!(ended.exit_code, Some(0));
    assert_eq!(ended.signal, crate::Signal::None);
    all.extend(crate::runner::take_phase_marks());
    runner.poll("other").unwrap();
    let timestamp = |name| all.iter().find(|(n, _)| *n == name).unwrap().1;
    assert!(timestamp("container_start_begin") <= timestamp("process_started"));
    assert!(timestamp("process_started") <= timestamp("process_exited"));
    assert!(timestamp("process_exited") <= timestamp("exit_seen"));
    let marks: Vec<_> = all
        .into_iter()
        .filter(|(name, _)| !name.starts_with("process_"))
        .collect();
    let names: Vec<_> = marks.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "runner_start",
            "compose_prepare_begin",
            "project_claim_begin",
            "project_claim_end",
            "override_write_begin",
            "override_write_end",
            "compose_prepare_end",
            "resolved_config_begin",
            "resolved_config_end",
            "create_volumes_begin",
            "create_volumes_end",
            "compose_create_begin",
            "compose_client_spawn_begin",
            "compose_client_spawn_end",
            "compose_client_wait_end",
            "compose_create_end",
            "create_inspect_begin",
            "create_inspect_end",
            "container_start_begin",
            "container_start_end",
            "poll_begin",
            "exit_seen",
            "log_capture_begin",
            "log_capture_end",
            "outputs_copy_begin",
            "state_copy_begin",
            "state_copy_end",
            "outputs_copy_end",
            "ended_recorded",
            "teardown_begin",
            "teardown_end",
            "poll_end"
        ]
    );
    assert!(marks.windows(2).all(|pair| pair[0].1 <= pair[1].1));
}

#[test]
fn cancel_racing_a_noted_exit_is_cancelled() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    runner.set_exit_wake(wake);
    runner
        .start(RunRequest {
            id: "cancel-race",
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
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        runner.cancel("cancel-race").unwrap().outcome,
        Some(Outcome::Cancelled)
    );
}

#[test]
fn detailed_poll_marks_are_limited_to_young_attempts() {
    let ms = wrq_core::UnixMillis::from_millis;
    assert!(crate::runner::detailed_poll_enabled(ms(1_000), ms(999)));
    assert!(crate::runner::detailed_poll_enabled(ms(1_000), ms(1_000)));
    assert!(crate::runner::detailed_poll_enabled(ms(1_000), ms(30_999)));
    assert!(!crate::runner::detailed_poll_enabled(ms(1_000), ms(31_000)));
    crate::runner::take_phase_events();
    crate::runner::detailed_mark("old", "poll_begin", false);
    assert!(crate::runner::take_phase_events().is_empty());
}
#[test]
fn frozen_age_saturates_at_the_saved_counter_limit_and_on_clock_rollback() {
    let ms = wrq_core::UnixMillis::from_millis;
    let mut time = crate::FreezeTime {
        since_ms: Some(5),
        total_ms: u64::MAX - 1,
        last_unfreeze_ms: Some(u64::MAX - 1),
        ..Default::default()
    };
    assert_eq!(time.elapsed_ms(4), u64::MAX - 1);
    assert_eq!(time.elapsed_ms(8), u64::MAX);
    time.close(ms(8));
    assert_eq!(time.total_ms, u64::MAX);
    assert_eq!(time.since_ms, None);
    assert!(!time.recently_unfrozen(u64::MAX - 2));
    assert!(time.recently_unfrozen(u64::MAX));
}
