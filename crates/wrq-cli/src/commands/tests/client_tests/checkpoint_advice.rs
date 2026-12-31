/// A paused or OOM model check at size small with a checkpoint written by 4 workers, as a reply
/// carries it: without its job file, and with the workers a TLC checkpoint fixes when `engine` is TLC.
fn checkpointed(engine: &str) -> wrq_manager::Job {
    serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"model", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Paused", "outcome":null, "size":"Small",
        "submitted_at":"1970-01-01T00:00:00.000Z", "cpu_ids":[], "attempt":null, "fault":null, "lease_until":"1970-01-01T00:00:00.000Z",
        "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlc x"},
        "checkpoint":{"attempt":"abc", "recovery":{"cpus":4,"fingerprint":55}},
        "checkpoint_workers":(engine == "tlc").then_some(4)
    }))
    .unwrap()
}

#[test]
fn a_tlc_checkpoint_is_resumed_with_more_time_or_memory_and_keeps_its_workers() {
    // TLC recovers only with the threads that wrote its checkpoint, so a bigger size is no help.
    let paused = wrq_runner::Outcome::Paused("at its 300s cap".into());
    let report = crate::client::job_explanation(&checkpointed("tlc"), &paused);
    assert!(report
        .lines()
        .next()
        .unwrap()
        .ends_with("It continues with 4 workers, the count its TLC checkpoint fixes."));
    assert_eq!(
        report.lines().nth(2).unwrap().trim(),
        "wrq tla resume abc --timeout 10m"
    );
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlc"), &wrq_runner::Outcome::Oom),
        "oom: killed at its memory limit; resume with wrq tla resume abc --memory <higher>; \
         it continues with 4 workers, the count its TLC checkpoint fixes"
    );
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlx"), &paused)
            .lines()
            .nth(2)
            .unwrap()
            .trim(),
        "wrq tla resume abc --size medium"
    );
}

#[test]
fn a_pause_at_the_disk_cap_names_the_cap_and_a_resume_that_moves_it() {
    let paused = wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
        wrq_runner::PauseKind::Cap,
        "at its disk cap of 20.0 GiB (20.4 GiB reached); checkpoint snapshot-3",
    ));
    // The next size has a bigger cap.
    assert_eq!(
        crate::client::job_explanation(&checkpointed("tlx"), &paused)
            .lines()
            .nth(2)
            .unwrap()
            .trim(),
        "wrq tla resume abc --size medium"
    );
    let mut medium = checkpointed("tlx");
    medium.size = Some(wrq_core::Size::Medium);
    let report = crate::client::job_explanation(&medium, &paused);
    assert_eq!(
        report.lines().nth(2).unwrap().trim(),
        "wrq tla resume abc --size big"
    );
    // A longer timeout does not: only the host config can.
    let report = crate::client::job_explanation(&checkpointed("tlc"), &paused);
    assert!(report.contains("A host operator must raise the disk cap before resuming."));
    assert_eq!(report.lines().nth(2).unwrap().trim(), "wrq tla resume abc");
}
