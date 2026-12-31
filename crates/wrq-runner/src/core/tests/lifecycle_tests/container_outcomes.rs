fn container(service: &str) -> Container {
    Container {
        id: "id".into(),
        name: String::new(),
        image: String::new(),
        kernel_oom: false,
        config: ContainerConfig {
            stop_signal: None,
            working_dir: "/work".into(),
            labels: std::collections::BTreeMap::from([(
                "com.docker.compose.service".into(),
                service.into(),
            )]),
        },
        state: ContainerState {
            running: true,
            status: "exited".into(),
            started_at: String::new(),
            finished_at: String::new(),
            oom: false,
            exit_code: 0,
            error: String::new(),
        },
    }
}

// The first three partial states are verbatim comment 65322; created is
// synthetic. The comment omitted StartedAt and the envelope, supplied here for decide.
fn podman_containers() -> Vec<Container> {
    let states: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/podman-inspect-states.json"
    ))
    .unwrap();
    states
        .into_iter()
        .map(|state| {
            let mut value = serde_json::json!({
                "Id": "id",
                "Config": {"WorkingDir": "/work", "Labels": {"com.docker.compose.service": "job"}},
                "State": {"StartedAt": "2026-11-15T10:39:54Z", "OOMKilled": false, "Error": ""}
            });
            value["State"]
                .as_object_mut()
                .unwrap()
                .extend(state.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        })
        .collect()
}

#[test]
fn recorded_podman_inspect_states_settle_only_completed_containers() {
    let mut a = attempt();
    a.started_ms = 1_794_738_000_000; // 2026-11-15T10:20:00Z, before the recorded finish.
    a.timeout_ms = 3_600_000;
    let containers = podman_containers();
    assert_eq!(containers.len(), 4);
    for (main, expected) in containers.into_iter().zip([
        None,
        Some(Outcome::Passed),
        Some(Outcome::Passed),
        Some(Outcome::Error("attempt start interrupted".into())),
    ]) {
        assert_eq!(decide(&a, &[main], false), expected);
    }
}

#[test]
fn stopped_requires_valid_completed_timestamps_and_not_running() {
    let a = attempt();
    for (started, finished) in [
        ("", "2026-11-15T10:39:55Z"),
        ("invalid", "2026-11-15T10:39:55Z"),
        ("0001-01-01T00:00:00Z", "2026-11-15T10:39:55Z"),
        ("2026-11-15T10:39:54Z", ""),
        ("2026-11-15T10:39:54Z", "invalid"),
        ("2026-11-15T10:39:54Z", "0001-01-01T00:00:00Z"),
        ("2026-11-15T10:39:55Z", "2026-11-15T10:39:55Z"),
        ("2026-11-15T10:39:56Z", "2026-11-15T10:39:55Z"),
        // Finish is earlier in real time despite the later wall-clock spelling.
        ("2026-11-15T10:39:54Z", "2026-11-15T11:39:55+02:00"),
    ] {
        let mut main = podman_containers().swap_remove(1);
        main.state.started_at = started.into();
        main.state.finished_at = finished.into();
        assert_eq!(
            decide(&a, &[main], false),
            Some(Outcome::Error("attempt start interrupted".into())),
            "start={started}, finish={finished}"
        );
    }
    let mut main = podman_containers().swap_remove(1);
    main.state.running = true;
    assert_eq!(decide(&a, std::slice::from_ref(&main), false), None);
    main.state.running = false;
    main.state.status = "created".into();
    assert_eq!(
        decide(&a, &[main], false),
        Some(Outcome::Error("attempt start interrupted".into()))
    );
}

// r[verify jobs.container-exit]
#[test]
fn stopped_preserves_exited_outcomes_and_precedence() {
    for status in ["stopped", "exited", "dead"] {
        let mut a = attempt();
        a.started_ms = 1_794_738_000_000;
        a.timeout_ms = 3_600_000;
        let mut main = podman_containers().swap_remove(1);
        main.state.status = status.into();
        // A one-nanosecond attempt, with start expressed in another offset.
        main.state.started_at = "2026-11-15T11:39:55.442896829+01:00".into();
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Passed)
        );
        main.state.exit_code = 23;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Failed(23))
        );
        main.state.exit_code = 137;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Failed(137))
        );
        a.timeout_ms = 1;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Timeout)
        );
        main.state.oom = true;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Oom)
        );
        for reason in [Outcome::Cancelled, Outcome::Timeout] {
            a.stop_reason = Some(reason.clone());
            assert_eq!(decide(&a, std::slice::from_ref(&main), false), Some(reason));
        }
    }
}

// r[verify jobs.container-oom]
#[test]
fn retained_kernel_evidence_and_plain_137() {
    let mut a = attempt();
    let mut main = container("job");
    main.state.running = false;
    main.state.exit_code = 137;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Failed(137)));

    main = container("job");
    main.state.running = false;
    main.state.exit_code = 137;
    main.kernel_oom = true;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Oom));

    for reason in [Outcome::Timeout, Outcome::Cancelled] {
        a.stop_reason = Some(reason.clone());
        main = container("job");
        main.state.running = false;
        main.kernel_oom = true;
        assert_eq!(decide(&a, &[main], false), Some(reason));
    }
    a.stop_reason = None;
    let mut sidecar = container("db");
    sidecar.kernel_oom = true;
    assert_eq!(
        decide(&a, &[container("job"), sidecar], false),
        Some(Outcome::Oom)
    );
}

// r[verify jobs.container-oom]
// r[verify jobs.container-exit]
#[test]
fn settle_precedence_and_sidecar_facts() {
    let mut a = attempt();
    let mut main = container("job");
    assert_eq!(
        decide(&a, &[container("db")], false),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(
        decide(&a, &[], true),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(decide(&a, &[main], false), None);
    main = container("job");
    main.state.running = false;
    assert_eq!(
        decide(&a, &[container("db"), main], false),
        Some(Outcome::Passed)
    );
    main = container("job");
    main.state.running = false;
    main.state.exit_code = 23;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Failed(23)));
    let mut db = container("db");
    db.state.oom = true;
    assert_eq!(
        decide(&a, &[container("job"), db], false),
        Some(Outcome::Oom)
    );
    db = container("db");
    db.state.error = "host fault".into();
    assert_eq!(
        decide(&a, &[container("job"), db], false),
        Some(Outcome::Error("host fault".into()))
    );
    a.stop_reason = Some(Outcome::Cancelled);
    assert_eq!(decide(&a, &[container("job")], false), None);
    assert_eq!(decide(&a, &[], false), Some(Outcome::Cancelled));
}

// r[verify jobs.container-exit]
#[test]
fn late_observation_uses_finish_time_and_created_is_not_passed() {
    let a = attempt();
    let mut main = container("job");
    main.state.running = false;
    main.state.status = "created".into();
    assert_eq!(
        decide(&a, &[main], false),
        Some(Outcome::Error("attempt start interrupted".into()))
    );
    main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.101Z".into();
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Timeout));
    main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.100Z".into();
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Passed));

    let mut frozen = a;
    frozen.overload_freeze.total_ms = 350;
    let mut main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.450Z".into();
    assert_eq!(decide(&frozen, &[main], false), Some(Outcome::Passed));
}

#[test]
fn a_job_the_runner_stopped_on_is_interrupted_when_its_containers_are_gone() {
    use crate::RUNNER_STOP;
    let stopped_reason = Some(Outcome::Error(RUNNER_STOP.into()));
    let mut a = attempt();
    // Without the marker the reason is the host restart's, for a changed boot id or a lost container.
    assert_eq!(
        decide(&a, &[], false),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(
        decide(&a, &[], true),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    a.runner_stopped = true;
    assert_eq!(decide(&a, &[], false), stopped_reason);
    assert_eq!(decide(&a, &[], true), stopped_reason);
    // Containers that survived the stop are not gone: the job carries on.
    let mut main = podman_containers().swap_remove(0);
    main.state.running = true;
    assert_eq!(decide(&a, &[main], false), None);
}

// r[verify jobs.interrupted-container]
#[test]
fn a_container_job_with_no_container_ends_70_naming_the_restart() {
    use crate::{lifecycle::HOST_RESTART, Phase};
    let mut a = attempt();
    assert_eq!(a.phase, Phase::Running);
    // A changed boot id, and a started job found gone with no marker (a killed runner, a daemon
    // restart), end the same way: exit code 70 and a reason that names the restart.
    for rebooted in [true, false] {
        let ended = decide(&a, &[], rebooted).unwrap();
        assert_eq!(
            ended,
            Outcome::Error("interrupted by a host restart".into())
        );
        assert_eq!(ended.exit_code(), 70);
    }
    assert_eq!(HOST_RESTART, "interrupted by a host restart");
    // A start that was cut off never created its containers: that is the truer reason there.
    a.phase = Phase::Queued;
    assert_eq!(
        decide(&a, &[], false),
        Some(Outcome::Error(
            "attempt container missing or start interrupted".into()
        ))
    );
}
