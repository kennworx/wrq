// r[verify cluster.placement-eligibility]
#[test]
fn old_and_enforcer_unready_runners_keep_legacy_lost_grace() {
    for instance in [None, Some("runner")] {
        let mut submission = container("job");
        submission.rerun_on_loss = true;
        let (mut rig, peer) = lease_rig(instance, false, submission);
        rig.step(0);
        peer.0.lock().unwrap().silent = true;
        rig.step(150_000);
        assert_eq!(rig.job("job").phase, Phase::Running);
        rig.step(630_000);
        assert_eq!(rig.job("job").contact, JobContact::HostLost);
        assert!(rig.job("job").host_lost_cpu_hold);
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

// r[verify cluster.placement-eligibility]
#[test]
fn downgrade_between_discovery_and_start_never_falls_back_to_legacy_start() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().refuses_start = true;
    rig.step(0);
    assert!(rig.job("job").attempt.is_none());
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == PLACEMENT_LAUNCH));
    assert!(peer.calls.iter().all(|call| call.verb != "runner-start"));
}

#[test]
fn placement_preparation_failure_settles_without_an_execution_grant() {
    use std::io::Write as _;
    struct Local {
        root: std::path::PathBuf,
        runner: wrq_runner::Runner,
    }
    impl RunnerClient for Local {
        fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
            let reply = crate::runner_service_tests::placement_wire_call(
                &self.root,
                &self.runner,
                &request.verb,
                serde_json::to_value(request)?,
            );
            crate::runner_transport::runner_result(&request.verb, serde_json::from_value(reply)?)
        }
    }
    let fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    let root = rig.root.path().canonicalize().unwrap().join("runner");
    let config = wrq_runner::RunnerConfig {
        host: "0".into(),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let ready = std::fs::File::create(expiry.join("settlement-ready")).unwrap();
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    write!(&ready, "{}\n{}", runner.instance(), engine.text().trim()).unwrap();
    ready.try_lock().unwrap();
    let local = Arc::new(Local { root, runner });
    rig.remotes.insert("0".into(), local.clone());
    for (id, policy, expected) in [
        ("job", "", "docker compose pull failed"),
        (
            "no-pull",
            "    pull_policy: never\n",
            "pull_policy is never",
        ),
        (
            "refresh",
            "    pull_policy: always\n",
            "docker compose create failed",
        ),
        ("image-mount", "", "docker compose create failed"),
        ("external-volume", "", "docker compose create failed"),
        ("external-network", "", "docker compose create failed"),
    ] {
        if id == "refresh" {
            // Keep a local copy even though the service's registry has become unavailable.
            fake.image("missing.invalid/unavailable:1", rig.root.path());
        }
        let mut submission = container(id);
        let compose = if id == "image-mount" {
            fake.image("alpine:3.20", rig.root.path());
            "services:\n  job:\n    image: alpine:3.20\n    volumes: [{type: image, source: missing.invalid/mount:1, target: /mount}]\n".into()
        } else if id == "external-volume" {
            fake.image("busybox:1.37", rig.root.path());
            "services:\n  job:\n    image: busybox:1.37\n    volumes: [shared:/data]\nvolumes:\n  shared: {external: true}\n".into()
        } else if id == "external-network" {
            "services:\n  job:\n    image: alpine:3.20\n    networks: [shared]\nnetworks:\n  shared: {external: true}\n".into()
        } else {
            format!("services:\n  job:\n    image: missing.invalid/unavailable:1\n{policy}    volumes: [data:/data]\nvolumes:\n  data: {{}}\n")
        };
        submission.archive = crate::archive_tests::archive_files(&[("compose.yml", &compose)]);
        rig.submit(submission);
        rig.step(crate::service::now());
        let attempt = local.runner.attempt(id).unwrap();
        assert!(
            matches!(attempt.outcome, Some(Outcome::Error(ref error)) if error.contains(expected)),
            "{attempt:?}"
        );
        assert!(
            attempt.cleaned,
            "{id}: a definite pre-container failure must clean up on the same boot"
        );
        assert!(local.runner.resources(id).unwrap().is_empty());
        assert_eq!(rig.job(id).outcome, attempt.outcome);
        assert!(rig.job(id).placement_lease.is_none());
        assert_eq!(
            rig.job(id).placement_preparation.is_none(),
            matches!(
                id,
                "refresh" | "image-mount" | "external-volume" | "external-network"
            )
        );
        assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    }
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build")));
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --build job")));
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains(" pull job"))
            .count(),
        1
    );
}
