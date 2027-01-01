impl Fixture {
    /// Put this build in the volume as `version`, where `versions/<version>/wrq` is, with the
    /// manifest its `version --check` supports.
    fn place_version(&self, version: &str) -> PathBuf {
        let binary = self.root().join("state/versions").join(version).join("wrq");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        let staged = binary.with_file_name("wrq.new");
        let executable = env!("CARGO_BIN_EXE_wrq");
        if let Err(error) = fs::hard_link(executable, &staged) {
            // CI mounts tmp and target separately. Copy at most once per fixture.
            assert_eq!(error.kind(), std::io::ErrorKind::CrossesDevices);
            let local = self.root().join("bin/version-source");
            if !local.exists() {
                fs::copy(executable, &local).unwrap();
            }
            fs::hard_link(local, &staged).unwrap();
        }
        fs::rename(&staged, &binary).unwrap();
        // Renaming two hard links to the same inode is a no-op.
        if staged.exists() {
            fs::remove_file(&staged).unwrap();
        }
        let facts = wrq_manager::Facts::of_this_build();
        fs::write(
            binary.with_file_name("manifest.toml"),
            format!(
                "version = '{version}'\nprotocol = {}\nledger_schema = {}\n",
                facts.protocol, facts.ledger_schema
            ),
        )
        .unwrap();
        binary
    }
    /// Wait until `path` exists.
    fn wait_for(path: &Path) {
        let started = Instant::now();
        while !path.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "{}",
                path.display()
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    /// Wait until a process runs `binary`.
    fn wait_binary(binary: &Path, mut read: impl FnMut() -> std::io::Result<PathBuf>) {
        let started = Instant::now();
        loop {
            match read() {
                Ok(current) if current == binary => return,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("reading the running binary: {error}"),
            }
            assert!(
                started.elapsed() < Duration::from_secs(120),
                "service did not switch to {}",
                binary.display()
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    /// Wait until the service runs `binary` and answers.
    fn wait_running_binary(&self, binary: &Path) {
        Self::wait_binary(binary, || {
            fs::read_link(format!("/proc/{}/exe", self.server.id()))
        });
        self.wait_ready();
    }
    /// The file the service's process runs, which an `exec` in place changes and its pid does not.
    fn running_binary(&self) -> PathBuf {
        fs::read_link(format!("/proc/{}/exe", self.server.id())).unwrap()
    }
    /// Ask the service to exec an already staged test version.
    fn reload_to(&self, version: &str) {
        let reloaded = self.cmd(&["reload"]).output().unwrap();
        assert!(
            reloaded.status.success(),
            "{}",
            String::from_utf8_lossy(&reloaded.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&reloaded.stdout),
            format!("host config reloaded; switching to version {version}\n")
        );
    }
    /// The text the service has logged.
    fn log(&self) -> String {
        fs::read_to_string(self.root().join("server.log")).unwrap()
    }
}

#[test]
fn placing_a_version_again_does_not_write_the_running_executable() {
    let fixture = Fixture::new();
    let binary = fixture.place_version("999.0.0");
    fixture.reload_to("999.0.0");
    Fixture::wait_binary(&binary, || {
        fs::read_link(format!("/proc/{}/exe", fixture.server.id()))
    });
    fixture.place_version("999.0.0");
    fixture.wait_ready();
}

#[test]
fn local_version_reports_handover_only_under_a_capable_launcher() {
    for supported in ["0", "1"] {
        let fixture = Fixture::with_env(
            Fixture::DEFAULT_HOST,
            "8",
            &[
                ("WRQ_STARTUP_TOKEN", "fixture"),
                ("WRQ_HANDOVER_SUPPORTED", supported),
            ],
        );
        let mut input = serde_json::to_vec(&Request::new("version")).unwrap();
        input.push(b'\n');
        let mut output = Vec::new();
        wrq_manager::proxy(
            &fixture.root().join("state"),
            "version",
            input.as_slice(),
            &mut output,
        )
        .unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(reply["code"], 0);
        assert_eq!(
            reply.get("handover").and_then(serde_json::Value::as_bool),
            (supported == "1").then_some(true)
        );
    }
}

#[test]
fn reload_does_not_select_an_uncooperative_schema_raise_refused_by_launcher() {
    let mut fixture = Fixture::new();
    let root = fixture.root().join("state");
    // Release the initialized ledger so the launcher can start the real predecessor.
    Fixture::signal(&fixture.server, "-TERM");
    assert!(fixture.server.wait().unwrap().success());
    fixture.place_version("998.0.0");
    let candidate = fixture.place_version("999.0.0");
    let protocol = wrq_core::PROTOCOL_VERSION;
    let schema = wrq_manager::LEDGER_SCHEMA + 1;
    fs::write(
        candidate.with_file_name("manifest.toml"),
        format!("version='999.0.0'\nprotocol={protocol}\nledger_schema={schema}\n"),
    )
    .unwrap();
    fs::remove_file(&candidate).unwrap();
    fs::write(&candidate, format!("#!/bin/sh\nif [ \"$1\" = version ]; then echo '{{\"protocol\":{protocol},\"ledger_schema\":{schema},\"handover\":true}}'; else touch \"$WRQ_ROOT/migration-started\"; fi\n")).unwrap();
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("backup-pre-schema-1"), "operator file").unwrap();
    fixture.spawn_server_as(false);
    fixture.wait_ready();
    let startup = wrq_manager::Startup::read(&root).unwrap();
    assert_eq!(startup.version, "998.0.0");
    assert_eq!(startup.step, "service up");
    #[cfg(target_os = "linux")]
    assert_eq!(
        fs::read_link(format!("/proc/{}/exe", startup.pid)).unwrap(),
        root.join("versions/998.0.0/wrq")
    );
    // The predecessor must respect the launcher's refusal on reload.
    let reload = fixture.cmd(&["reload"]).output().unwrap();
    assert!(reload.status.success(), "{reload:?}");
    assert_eq!(reload.stdout, b"host config reloaded\n");
    assert!(!root.join("migration-started").exists());
    assert!(fs::read_to_string(candidate.with_file_name("failed"))
        .unwrap()
        .contains("does not advertise working-ledger support"));
}

#[test]
fn marker_write_failure_keeps_the_fallback_up_but_fences_reload() {
    let mut fixture = Fixture::new();
    let root = fixture.root().join("state");
    let candidate = fixture.place_version("999.0.0");
    let protocol = wrq_core::PROTOCOL_VERSION;
    let schema = wrq_manager::LEDGER_SCHEMA + 1;
    fs::write(
        candidate.with_file_name("manifest.toml"),
        format!("version='999.0.0'\nprotocol={protocol}\nledger_schema={schema}\n"),
    )
    .unwrap();
    fs::remove_file(&candidate).unwrap();
    fs::write(&candidate, format!("#!/bin/sh\nif [ \"$1\" = version ]; then echo '{{\"protocol\":{protocol},\"ledger_schema\":{schema},\"handover\":true}}'; else touch \"$WRQ_ROOT/migration-started\"; fi\n")).unwrap();
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("backup-pre-schema-1"), "operator file").unwrap();
    // This occupies the marker name without satisfying the reload check, even as root.
    let marker = candidate.with_file_name("failed");
    std::os::unix::fs::symlink("missing", &marker).unwrap();
    Fixture::signal(&fixture.server, "-TERM");
    assert!(fixture.server.wait().unwrap().success());
    fixture.spawn_server_as(false);
    fixture.wait_ready();
    assert!(
        fixture
            .log()
            .contains("does not advertise working-ledger support"),
        "{}",
        fixture.log()
    );
    assert!(
        fixture
            .log()
            .contains("cannot record failed version 999.0.0"),
        "{}",
        fixture.log()
    );
    fs::remove_file(marker).unwrap();
    let reload = fixture.cmd(&["reload"]).output().unwrap();
    assert!(!reload.status.success(), "{reload:?}");
    assert!(
        String::from_utf8_lossy(&reload.stderr).contains("use a unit restart"),
        "{reload:?}"
    );
    assert!(!root.join("migration-started").exists());
}

impl Fixture {
    fn remaining(&self, stage: &str) -> Duration {
        let left = self
            .scenario_deadline
            .unwrap()
            .saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "{stage}; service log:\n{}", self.log());
        left
    }

    /// Write a request to the inherited listener while neither version can accept it.
    fn request_during_switch(&mut self, request: &Request) -> (PathBuf, wrq_manager::Response) {
        use std::os::unix::net::UnixStream;

        let mut release = self.server.stdin.take().unwrap();
        let binary = self.place_version("999.0.0");
        fs::rename(&binary, binary.with_file_name("wrq.real")).unwrap();
        // Pass compatibility checks normally. Pause only the exec in place, before the new
        // service starts accepting. EOF releases the shell on panic without another child to join.
        fs::write(
            &binary,
            r#"#!/bin/sh
set -e
real="$0.real"
if [ "$1" = version ]; then exec "$real" "$@"; fi
printf 'test: waiting to start the new version\n' >&2
IFS= read -r release || exit 0
mv "$real" "$0"
exec "$0" "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();

        self.reload_to("999.0.0");
        while !self
            .log()
            .contains("test: waiting to start the new version")
        {
            wrq_runner::clock::sleep_blocking(
                self.remaining("runner did not reach the handoff")
                    .min(Duration::from_millis(10)),
            );
        }

        // A fresh listener cannot answer on this connection. Only the replacement can accept
        // the fully written request on the inherited listener, once we release it.
        let mut socket = UnixStream::connect(self.root().join("state/coordinator.sock")).unwrap();
        socket
            .set_write_timeout(Some(self.remaining("writing the handoff request")))
            .unwrap();
        writeln!(socket, "{}", request.verb).unwrap();
        serde_json::to_writer(&socket, request).unwrap();
        socket.write_all(b"\n").unwrap();
        release.write_all(b"start\n").unwrap();
        drop(release);
        socket
            .set_read_timeout(Some(self.remaining("waiting for the handoff reply")))
            .unwrap();
        let mut line = String::new();
        let read = BufReader::new(socket).read_line(&mut line);
        assert!(
            matches!(read, Ok(n) if n > 0),
            "{} queued during the handoff: {read:?}; service log:\n{}",
            request.verb,
            self.log()
        );
        let reply = serde_json::from_str(&line);
        assert!(
            reply.is_ok(),
            "{} queued during the handoff: invalid reply {line:?}; service log:\n{}",
            request.verb,
            self.log()
        );
        (binary, reply.unwrap())
    }
}
