/// A runner whose replies are scripted by the test.
struct Scripted(Box<dyn Fn(&RunnerRequest) -> Result<RunnerReply> + Send + Sync>);

impl RunnerClient for Scripted {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        (self.0)(request)
    }
}

fn reply_of(host: &str) -> Result<RunnerReply> {
    Ok(RunnerReply {
        host: Some(host.into()),
        version: wrq_core::PROTOCOL_VERSION,
        ..RunnerReply::default()
    })
}

fn fault_of(host: Option<&str>) -> anyhow::Error {
    crate::runner_transport::RunnerFault {
        message: "no such attempt".into(),
        safe_to_release: false,
        start_refused: false,
        host: host.map(Into::into),
        instance: None,
        engine_stalled_secs: None,
    }
    .into()
}

// r[verify cluster.host-answer]
#[test]
fn only_the_hosts_own_runner_has_answered() {
    use crate::pool_contact::answer_of;
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let c = &rig.coordinator;
    // Every kind of task must hear its own host's runner.
    for (id, host) in [("@1", "1"), ("$1", "1"), ("job-1", "0"), ("~job-1", "0")] {
        assert_eq!(
            answer_of(c, id, &reply_of(host)),
            Some((host.into(), true)),
            "{id}"
        );
        let other = if host == "0" { "1" } else { "0" };
        assert_eq!(
            answer_of(c, id, &reply_of(other)),
            Some((host.into(), false)),
            "{id}"
        );
    }
    // An older runner names no host in an attempt reply; the attempt's host stands in for it.
    let attempt = RunnerReply {
        attempt: Some(crate::pool_service_tests::ended_attempt()),
        ..RunnerReply::default()
    };
    assert_eq!(
        answer_of(c, "job-1", &Ok(attempt)),
        Some(("0".into(), true))
    );
    assert_eq!(
        answer_of(c, "job-1", &Ok(RunnerReply::default())),
        Some(("0".into(), false))
    );
    // A runner's own error is an answer if it names the host; a dead or slow transport is a miss.
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(Some("0")))),
        Some(("0".into(), true))
    );
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(Some("1")))),
        Some(("0".into(), false))
    );
    assert_eq!(
        answer_of(c, "job-1", &Err(fault_of(None))),
        Some(("0".into(), false))
    );
    let timeout = Err(anyhow::anyhow!("runner transport: timed out"));
    assert_eq!(answer_of(c, "job-1", &timeout), Some(("0".into(), false)));
    // A task of no placed job names no host.
    assert_eq!(answer_of(c, "gone", &reply_of("0")), None);
    assert_eq!(answer_of(c, "~gone", &reply_of("0")), None);
}

#[test]
fn a_retention_reply_from_another_runner_does_not_enable_placement() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.coordinator.start_contact_clocks(0);
    assert!(!rig.pool().hosts["0"].available);
    // Host 0's context reaches host 1's runner: neither call counts.
    for id in ["@0", "$0"] {
        crate::pool_service::settle_task(&mut rig.coordinator, id, reply_of("1"), 1_000).unwrap();
    }
    assert!(!rig.pool().hosts["0"].available);
    crate::pool_service::settle_task(&mut rig.coordinator, "$0", reply_of("0"), 2_000).unwrap();
    assert!(rig.pool().hosts["0"].available);
}
