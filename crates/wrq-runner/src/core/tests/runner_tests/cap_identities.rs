#[test]
fn cap_stop_uses_persisted_containers_before_listing() {
    check_cap_stop_container_identities(false, false, 0);
}

#[test]
fn cap_stop_legacy_attempt_lists_containers() {
    check_cap_stop_container_identities(true, false, 0);
}

#[test]
fn cap_stop_unfreezes_recorded_containers() {
    check_cap_stop_container_identities(false, true, 0);
}

#[test]
fn cap_stop_settles_when_a_recorded_sidecar_disappears() {
    check_cap_stop_container_identities(false, false, 1);
}

#[test]
fn cap_stop_settles_when_recorded_main_disappears() {
    check_cap_stop_container_identities(false, false, 2);
}

#[test]
fn cap_stop_unpause_completed_before_timeout_reconciles() {
    check_cap_stop_container_identities(false, true, 4);
}

#[test]
fn cap_stop_unpause_skips_running_sidecar() {
    check_cap_stop_container_identities(false, true, 3);
}

#[test]
fn cap_stop_unpause_skips_missing_sidecar() {
    check_cap_stop_container_identities(false, true, 5);
}

#[test]
fn cap_stop_frozen_inspection_timeout_retries() {
    check_cap_stop_container_identities(false, true, 6);
}

fn check_cap_stop_container_identities(legacy: bool, frozen: bool, missing: u8) {
    use crate::{Outcome, Pause, PauseKind, RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            docker_call_deadline: if missing == 3 || missing == 4 || missing == 6 {
                std::time::Duration::from_millis(200)
            } else {
                RunnerConfig::default().docker_call_deadline
            },
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-identity",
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
    let ids = attempt
        .container_identities
        .as_ref()
        .unwrap()
        .iter()
        .map(|identity| identity.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let mut removed_id = None;
    if missing == 1 || missing == 2 {
        let main = attempt.main_container_id.as_ref().unwrap();
        let id = ids
            .iter()
            .find(|id| (**id == *main) == (missing == 2))
            .unwrap()
            .clone();
        fake.docker(&["rm", "--force", &id]);
        removed_id = Some(id);
    }
    if legacy {
        attempt.container_identities = None;
    }
    if frozen {
        attempt = runner.set_frozen("cap-identity", true).unwrap();
    }
    if missing == 3 || missing == 5 {
        let sidecar = ids
            .iter()
            .find(|id| Some(*id) != attempt.main_container_id.as_ref())
            .unwrap();
        if missing == 3 {
            fake.docker(&["unpause", sidecar]);
        } else {
            fake.docker(&["rm", "--force", sidecar]);
        }
    }
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let stalled = shim_dir.path().join("stalled");
    let stopped = shim_dir.path().join("stopped");
    fake.set_stop_finished_offset_ms(Some(1));
    let timeout_after = missing == 4;
    let inspect_stall = missing == 6;
    let stalled_hook = stalled.clone();
    let stopped_hook = stopped.clone();
    fake.on_call(move |engine, op| {
        if let Some(gone) = &removed_id {
            if op == format!("stop {gone}") {
                return Some(Err(std::io::Error::other(format!(
                    "Error response from daemon: No such container: {gone}"
                ))));
            }
        }
        if inspect_stall && op.starts_with("inspect ") && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "inspect timed out",
            )));
        }
        if timeout_after && op.starts_with("unpause ") && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            if let Some(id) = op.strip_prefix("unpause ") {
                let _ = engine.docker(&["unpause", id]);
            }
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "unpause timed out",
            )));
        }
        if op.starts_with("list_containers") && !stopped_hook.exists() && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
        }
        if op.starts_with("stop ") {
            let _ = fs::write(&stopped_hook, "");
        }
        None
    });
    let before = fake.calls().len();
    let result = runner.stop(
        &mut attempt,
        Outcome::Paused(Pause::new(PauseKind::Cap, "cap")),
    );
    result.unwrap();
    if missing == 4 || missing == 6 {
        assert_ne!(attempt.phase, crate::Phase::Ended);
        runner
            .stop(
                &mut attempt,
                Outcome::Paused(Pause::new(PauseKind::Cap, "cap")),
            )
            .unwrap();
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
    }
    fake.clear_hook();
    if missing >= 3 {
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
        return;
    }
    if missing != 0 {
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
        return;
    }
    assert_eq!(stalled.exists(), legacy);
    let calls = fake.calls();
    let calls = &calls[before..];
    let stop = calls
        .iter()
        .position(|call| call.starts_with("stop -t "))
        .unwrap();
    for id in &ids {
        assert!(
            calls.iter().any(|call| call.starts_with("stop -t ")
                && call.split_whitespace().any(|word| word == id)),
            "{calls:?}"
        );
    }
    let listing = calls
        .iter()
        .position(|call| call.starts_with("list_containers"))
        .unwrap();
    if legacy {
        assert!(listing < stop, "{calls:?}");
    } else {
        assert!(stop < listing, "{calls:?}");
    }
}
