fn archive() -> String {
    compose_archive(b"services:\n  job:\n    image: alpine:3.20\n    command: ['sh', '-c', 'echo retained; exit 23']\n")
}

fn compose_archive(compose: &[u8]) -> String {
    use base64::Engine;
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(compose.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "compose.yml", &compose[..])
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

pub(crate) fn submitted(root: &std::path::Path) -> (crate::Job, String) {
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut submission = crate::manager_tests::submission();
    submission.archive = archive();
    submission.lease = None;
    // The job's 5 s limit counts from before `compose create`: too tight on a loaded host (as in `service_tests`).
    submission.job_file = submission
        .job_file
        .replace("timeout='5s'", "timeout='300s'");
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(submission.clone());
    coordinator.handle(&submit, 0).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.cpu_ids = vec![0];
    (job, submission.archive)
}

#[test]
fn fence_transport_does_not_wait_for_inherited_output_to_close() {
    use crate::runner_transport::{Remote, RunnerClient};
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let shim = "#!/bin/sh\n(sleep 2) &\nprintf 'transport exited' >&2\nexit 124\n";
    for name in ["docker", "timeout"] {
        let path = bin.path().join(name);
        fs::write(&path, shim).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = Remote {
        context: "test".into(),
        container: "test".into(),
    };
    let start = std::time::Instant::now();
    let error = remote
        .call(&RunnerRequest::new("runner-images-release-known", "job"))
        .unwrap_err();
    assert!(error.to_string().contains("transport exited"), "{error}");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "waited for inherited output"
    );
}

#[test]
fn inventory_transport_uses_a_longer_deadline() {
    use crate::runner_transport::RunnerClient;
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let timeout = bin.path().join("timeout");
    fs::write(
        &timeout,
        "#!/bin/sh\nprintf 'deadline=%s' \"$1\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&timeout, fs::Permissions::from_mode(0o755)).unwrap();
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = crate::runner_transport::Remote {
        context: "test".into(),
        container: "test".into(),
    };
    for (verb, expected) in [
        ("runner-images-inventory", "deadline=600"),
        ("runner-info", "deadline=5"),
        (crate::runner_transport::CPU_LOAD, "deadline=2"),
    ] {
        let error = remote
            .call(&RunnerRequest::new(verb, "images"))
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let error = remote
        .call(&RunnerRequest::new(
            crate::base_prune::CLEAR_INTAKE,
            "epoch",
        ))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("intake clearance outcome unknown"));
}

#[test]
fn exec_transport_names_the_side_with_the_older_protocol() {
    use crate::runner_transport::{Remote, RunnerClient, RunnerReply};
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir_in("../../tmp").unwrap();
    let timeout = bin.path().join("timeout");
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let remote = Remote {
        context: "test".into(),
        container: "test".into(),
    };
    for (version, side) in [(0, "runner"), (u32::MAX, "coordinator")] {
        let reply = serde_json::to_string(&RunnerReply {
            version,
            ..RunnerReply::default()
        })
        .unwrap();
        fs::write(
            &timeout,
            format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{reply}'\n"),
        )
        .unwrap();
        fs::set_permissions(&timeout, fs::Permissions::from_mode(0o755)).unwrap();
        let error = remote
            .call(&RunnerRequest::new("runner-info", ""))
            .unwrap_err();
        assert!(
            error.to_string().contains(&format!("update the {side}")),
            "{error}"
        );
    }
}

#[test]
fn docker_missing_runner_reports_a_host_fault() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (job, _) = submitted(root.path());
    let remote = crate::runner_transport::Remote {
        context: "default".into(),
        container: format!(
            "wrq-missing-runner-{}",
            root.path().file_name().unwrap().to_string_lossy()
        ),
    };
    let error = crate::runner_transport::RunnerClient::logs_checked(&remote, &job, 0).unwrap_err();
    let fault = error
        .downcast_ref::<crate::runner_transport::RunnerFault>()
        .unwrap();
    assert!(!fault.safe_to_release);
    assert!(fault.message.contains("runner transport"));
}
