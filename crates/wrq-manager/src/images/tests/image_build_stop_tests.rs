use super::*;
use runner_transport::{RunnerReply, RunnerRequest};

fn call<S: Store>(c: &mut Manager<S>, request: &Request) -> Response {
    let (client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    assert_eq!(
        crate::service::respond_parsed(
            c,
            &|_, _| anyhow::bail!("unexpected log read"),
            server,
            request,
            &|_| {}
        ),
        format!("verb={}", request.verb)
    );
    serde_json::from_reader(client).unwrap()
}

#[test]
fn image_build_operator_local_errors_and_status() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(root.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    c.local_host = Some(runner.config().host.clone());
    c.local_runner = Some(Arc::new(runner));
    assert!(call(&mut c, &Request::new(STATUS))
        .progress
        .ends_with("no active image builds"));
    let mut request = Request::new(STOP);
    assert!(call(&mut c, &request)
        .error
        .unwrap()
        .contains("missing image build key"));
    request.id = Some("a".repeat(64));
    request.host = Some("different".into());
    assert!(call(&mut c, &request)
        .error
        .unwrap()
        .contains("unknown host"));
    request.host = None;
    assert!(call(&mut c, &request)
        .error
        .unwrap()
        .contains("no active image build"));
}

struct VmExecStub {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    old_path: Option<std::ffi::OsString>,
}

impl VmExecStub {
    fn on_path() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bin = root.join("docker");
        let script = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{0}/calls.log'\n\
             verb=''\ncontainer=''\nprev=''\n\
             for arg in \"$@\"; do\n\
               if [ \"$prev\" = '-i' ]; then container=\"$arg\"; fi\n\
               prev=\"$arg\"\nverb=\"$arg\"\n\
             done\n\
             IFS= read -r req || true\n\
             printf '%s\\n' \"$req\" >> '{0}/vm_requests.log'\n\
             cat '{0}/reply_'\"$container\"'_'\"$verb\"'.json'\n",
            root.display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var_os("PATH");
        let mut new_path = std::ffi::OsString::from(root.as_os_str());
        if let Some(ref existing) = old_path {
            new_path.push(":");
            new_path.push(existing);
        }
        std::env::set_var("PATH", &new_path);
        Self {
            _dir: dir,
            root,
            old_path,
        }
    }

    fn vm_response(&self, container: &str, verb: &str, reply: &str) {
        std::fs::write(
            self.root.join(format!("reply_{container}_{verb}.json")),
            reply,
        )
        .unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn vm_requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("vm_requests.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }
}

impl Drop for VmExecStub {
    fn drop(&mut self) {
        match &self.old_path {
            Some(old) => std::env::set_var("PATH", old),
            None => std::env::remove_var("PATH"),
        }
    }
}

#[test]
fn image_build_operator_pool_checks_one_runner_for_both_operations() {
    let fake = VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut unregistered = Request::new(STATUS);
    unregistered.host = Some("1".into());
    assert!(call(&mut c, &unregistered)
        .error
        .unwrap()
        .contains("no runner registered"));
    assert!(fake.calls().is_empty());

    c.runners = crate::pool_service::build_remotes(c.state.pool.as_ref().unwrap(), None);
    for (verb, expected, key) in [
        (STATUS, RUNNER_STATUS, "images".into()),
        (STOP, RUNNER_STOP, "b".repeat(64)),
    ] {
        let reply = RunnerReply {
            version: wrq_core::PROTOCOL_VERSION,
            host: Some("1".into()),
            build_report: Some(expected.into()),
            ..Default::default()
        };
        fake.vm_response(
            "wrq-runner",
            expected,
            &serde_json::to_string(&reply).unwrap(),
        );
        let mut request = Request::new(verb);
        request.id = (verb == STOP).then(|| key.clone());
        assert!(call(&mut c, &request)
            .error
            .unwrap()
            .contains("select a host"));
        request.host = Some("1".into());
        assert_eq!(call(&mut c, &request).progress, expected);
        let op: RunnerRequest = serde_json::from_str(fake.vm_requests().last().unwrap()).unwrap();
        assert_eq!(op.expected_host.as_deref(), Some("1"));
        assert_eq!(op.id, key);
    }
    assert_eq!(fake.calls().len(), 2);
    assert!(fake
        .calls()
        .iter()
        .all(|call| call.starts_with("--context 1 exec -i wrq-runner")));
    let mut request = Request::new(STOP);
    request.id = Some("b".repeat(64));
    request.host = Some("1".into());
    let before = fake.vm_requests().len();
    fake.vm_response("wrq-runner", RUNNER_STOP, "");
    let message = call(&mut c, &request).error.unwrap();
    assert!(
        message.contains("outcome unknown") && message.contains("not retrying"),
        "{message}"
    );
    assert_eq!(fake.vm_requests().len(), before + 1);
    for (host, error, expected) in [
        (
            "1",
            Some("no verified build cgroup"),
            "no verified build cgroup",
        ),
        ("2", None, "host mismatch"),
        ("1", None, "did not return an image build report"),
    ] {
        let reply = RunnerReply {
            version: wrq_core::PROTOCOL_VERSION,
            host: Some(host.into()),
            error: error.map(str::to_owned),
            ..Default::default()
        };
        fake.vm_response(
            "wrq-runner",
            RUNNER_STOP,
            &serde_json::to_string(&reply).unwrap(),
        );
        let message = call(&mut c, &request).error.unwrap();
        assert!(message.contains(expected));
        assert_eq!(message.contains("outcome unknown"), error.is_none());
    }
}

#[test]
fn image_build_operator_runner_socket_checks_expected_host() {
    use std::{io::Write, sync::RwLock};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    for (verb, host, expected) in [
        (RUNNER_STOP, "other", "host mismatch"),
        (
            RUNNER_STOP,
            runner.config().host.as_str(),
            "no active image build",
        ),
        (
            RUNNER_STATUS,
            runner.config().host.as_str(),
            "no active image builds",
        ),
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
        let mut op = RunnerRequest::new(verb, &"a".repeat(64));
        op.expected_host = Some(host.into());
        writeln!(client, "{verb}\n{}", serde_json::to_string(&op).unwrap()).unwrap();
        crate::runner_service::respond(
            root.path(),
            &runner,
            &crate::runner_service::AttemptLocks::default(),
            &RwLock::new(()),
            server,
            crate::ArchiveLimits::default(),
        );
        let reply: RunnerReply = serde_json::from_reader(client).unwrap();
        assert!(reply
            .build_report
            .or(reply.error)
            .unwrap()
            .contains(expected));
    }
}
