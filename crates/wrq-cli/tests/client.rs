//! Public command contract before implementation.
#![expect(
    clippy::unwrap_used,
    reason = "acceptance test failures carry their call site"
)]
use std::path::Path;
use std::process::Command;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Stdio},
    time::{Duration, Instant},
};
use wrq_coordinator::Request;

// The `e2e` set: real Docker tests, plus the literal long reconnection window.
#[path = "support/dogfood_e2e.rs"]
mod e2e_dogfood;
#[path = "../../wrq-runner/tests/support/e2e_guard.rs"]
mod e2e_guard;
#[path = "support/reconnect_e2e.rs"]
mod e2e_reconnect;
#[path = "support/ruex_shaped_e2e.rs"]
mod e2e_ruex_shaped;
#[path = "support/owned.rs"]
mod owned;

#[test]
fn real_docker_guard_refuses_without_disposable_context() {
    std::env::remove_var("WRQ_TEST_DOCKER_CONTEXT");
    std::env::remove_var("WRQ_E2E_DOCKER_READY");
    std::env::remove_var("WRQ_URL");
    std::env::remove_var("WRQ_CONTEXT");
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    assert!(!e2e_guard::allowed());
    let _fake = wrq_runner::MockEngine::install();
    e2e_dogfood::docker_dogfood_clippy_job_reports_the_clippy_result();
    e2e_ruex_shaped::docker_ruex_shaped_database_job_output_limits_and_cleanup();
    e2e_ruex_shaped::docker_ruex_shaped_privileged_refusals_and_accepted_job();
}

#[test]
fn real_docker_cli_entry_points_require_the_e2e_guard() {
    for (source, name) in [
        (
            include_str!("support/dogfood_e2e.rs"),
            "docker_dogfood_clippy_job_reports_the_clippy_result",
        ),
        (
            include_str!("support/ruex_shaped_e2e.rs"),
            "docker_ruex_shaped_database_job_output_limits_and_cleanup",
        ),
        (
            include_str!("support/ruex_shaped_e2e.rs"),
            "docker_ruex_shaped_privileged_refusals_and_accepted_job",
        ),
    ] {
        assert!(
            source.contains(&format!(
                "fn {name}() {{\n    if !super::e2e_guard::allowed()"
            )),
            "{name} must refuse before creating a fixture"
        );
    }
}

#[test]
fn image_previews_refuse_missing_metadata_and_yes_never_contacts_runner() {
    let fixture = Fixture::new();
    for args in [
        vec!["images", "prune"],
        vec!["images", "prune", "--dry-run", "--json"],
    ] {
        let output = fixture.cmd(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stdout)
            .contains("removal needs --adopt-unlabelled --yes"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("error: image retention metadata is not recorded yet (the previous version and its needed image ids): the version-switch prune of B2c provides it"));
    }
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let output = fixture.cmd(&["images", "prune", "--yes"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!fixture.root().join("state/reconnect-attempts").exists());
}

#[test]
fn an_old_coordinator_preview_prints_but_cannot_be_confirmed() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let preview = root.join("old-preview.json");
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        image_inventory: Some("old inventory\n".into()),
        adoption_preview: Some(wrq_runner::AdoptionPreview {
            host: None,
            min_age_s: 86400,
            dangling: false,
            images: vec![],
        }),
        ..Default::default()
    };
    fs::write(
        root.join("state/old-response"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    let shim = root.join("bin/docker");
    fs::write(
        &shim,
        "#!/bin/sh\ncat >/dev/null\ncat \"$WRQ_ROOT/old-response\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let dry = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            preview.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(String::from_utf8_lossy(&dry.stdout).contains("old inventory"));
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            preview.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!yes.status.success());
    assert!(
        String::from_utf8_lossy(&yes.stderr).contains("regenerate the preview with this client")
    );
}

#[test]
fn legacy_hostless_preview_is_refused() {
    let fixture = Fixture::new();
    let path = fixture.root().join("legacy.json");
    fs::write(&path, r#"{"min_age_s":86400,"dangling":false,"images":[]}"#).unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("regenerate the preview with this client")
    );
}

#[test]
fn hostless_preview_cannot_be_confirmed_on_another_service() {
    let first = Fixture::new();
    let second = Fixture::new();
    let path = first.root().join("preview.json");
    let preview = first
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let confirm = second
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !confirm.status.success(),
        "confirmation on a different service succeeded"
    );
}

#[test]
fn a_preview_remembers_its_host() {
    let fixture = Fixture::new();
    let host = format!(
        "client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let path = fixture.root().join("host-preview.json");
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--host",
            &host,
            "--preview-file",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(preview["host"], host);
}

#[test]
fn yes_with_a_preview_of_another_host_is_refused() {
    let fixture = Fixture::new();
    let path = fixture.root().join("host-preview.json");
    fs::write(
        &path,
        r#"{"min_age_s":86400,"dangling":false,"images":[],"host":"first"}"#,
    )
    .unwrap();
    for args in [vec!["--host", "second"], vec![]] {
        let mut command = fixture.cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ]);
        let output = command.args(args).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("first"),
            "{error}"
        );
    }
}

#[test]
fn without_yes_nothing_is_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    fake.image("wrq-old:latest", &fixture.root());
    let preview = fixture.root().join("approved.json");
    let preview = preview.to_str().unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            preview,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("would remove"));
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            preview,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("removed "));
}

#[test]
fn an_image_that_appeared_after_the_preview_is_not_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    let file = fixture.root().join("preview.json");
    let file = file.to_str().unwrap();
    fake.image("wrq-before:latest", &fixture.root());
    let preview = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            file,
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fake.image("wrq-after:latest", &fixture.root());
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            file,
        ])
        .output()
        .unwrap();
    assert!(
        yes.status.success(),
        "{}",
        String::from_utf8_lossy(&yes.stderr)
    );
    assert_eq!(
        fake.docker(&["image", "inspect", "wrq-after:latest"]).code,
        0
    );
    assert_eq!(fake.docker(&["image", "rm", "wrq-after:latest"]).code, 0);
}

#[test]
fn an_image_that_became_eligible_after_the_preview_is_not_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    fake.image("wrq-used:latest", &fixture.root());
    let container = fake.docker(&["create", "wrq-used:latest"]);
    let file = fixture.root().join("preview.json");
    let path = file.to_str().unwrap();
    let preview = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            path,
        ])
        .output()
        .unwrap();
    assert!(preview.status.success());
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            path,
        ])
        .output()
        .unwrap();
    assert!(yes.status.success());
    assert_eq!(
        fake.docker(&["image", "inspect", "wrq-used:latest"]).code,
        0
    );
    assert_eq!(fake.docker(&["image", "rm", "wrq-used:latest"]).code, 0);
}

#[test]
fn invalid_preview_files_are_refused() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.json");
    let path = file.to_str().unwrap();
    let run = || {
        fixture
            .cmd(&[
                "images",
                "prune",
                "--adopt-unlabelled",
                "--yes",
                "--from-preview",
                path,
            ])
            .output()
            .unwrap()
    };
    assert!(!run().status.success());
    fs::write(&file, "not json").unwrap();
    assert!(!run().status.success());
    fs::write(
        &file,
        r#"{"min_age_s":86400,"dangling":false,"images":[{"id":"","names":["wrq-a"]}]}"#,
    )
    .unwrap();
    assert!(!run().status.success());
}

#[test]
fn yes_without_a_preview_file_is_refused() {
    let fixture = Fixture::new();
    let output = fixture
        .cmd(&["images", "prune", "--adopt-unlabelled", "--yes"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn a_changed_policy_is_refused() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.json");
    let file = file.to_str().unwrap();
    assert!(fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            file
        ])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "1h",
            "--from-preview",
            file,
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("policy"));
}

#[test]
fn an_existing_preview_file_is_not_overwritten() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.json");
    fs::write(&file, "untouched").unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(file).unwrap(), "untouched");
}

struct Fixture {
    dir: tempfile::TempDir,
    server: Child,
    bin_path: String,
    reconnect_secs: &'static str,
    scenario_deadline: Option<Instant>,
    /// The fake Docker the service and the test use, first on the test's `PATH`; `None` for one
    /// of the few tests that still need a real Docker. Dropped after the fixture's own cleanup.
    docker: Option<wrq_runner::MockSocketServer>,
}

impl Fixture {
    const DEFAULT_HOST: &str =
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";

    fn new() -> Self {
        Self::with_host(Self::DEFAULT_HOST)
    }
    /// A service on the host's real Docker, for a test the fake cannot serve yet.
    fn on_real_docker(config: &str) -> Self {
        Self::start(config, "8", &[], None, None)
    }
    fn with_host(config: &str) -> Self {
        Self::with_host_and_reconnect(config, "8")
    }
    fn with_host_and_reconnect(config: &str, reconnect_secs: &'static str) -> Self {
        Self::with_env(config, reconnect_secs, &[])
    }
    /// A service started with the extra environment `extra`.
    fn with_env(config: &str, reconnect_secs: &'static str, extra: &[(&str, &str)]) -> Self {
        Self::start(
            config,
            reconnect_secs,
            extra,
            Some(wrq_runner::MockSocketServer::start()),
            None,
        )
    }
    /// A service started with the extra environment `extra`, on the fake `docker` or a real one.
    fn start(
        config: &str,
        reconnect_secs: &'static str,
        extra: &[(&str, &str)],
        docker: Option<wrq_runner::MockSocketServer>,
        scenario_deadline: Option<Instant>,
    ) -> Self {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::create_dir(root.join("state")).unwrap();
        let program = if let Some(fake) = &docker {
            fake.bin().join("docker").display().to_string()
        } else {
            let real = Command::new("which").arg("docker").output().unwrap();
            String::from_utf8(real.stdout).unwrap().trim().to_owned()
        };
        let shim = format!("#!/bin/sh\nif [ \"$1\" = --context ]; then if [ -f \"$WRQ_ROOT/disconnect\" ]; then echo attempt >> \"$WRQ_ROOT/reconnect-attempts\"; echo disconnected >&2; exit 1; fi; if [ -f \"$WRQ_ROOT/slow-client\" ]; then echo slow >> \"$WRQ_ROOT/slow-client-calls\"; sleep 0.2; echo disconnected >&2; exit 1; fi; shift 6; if [ \"${{WRQ_TEST_SHORT_LEASE:-}}\" = 1 ] && [ \"$2\" = submit ]; then jq -c 'del(.submission.lease_window_ms)' | \"$WRQ_TEST_BIN\" \"$@\"; exit $?; fi; exec \"$WRQ_TEST_BIN\" \"$@\"; fi\nif [ -n \"${{WRQ_ROLLBACK_TO:-}}\" ] && [ -f \"$WRQ_ROOT/block-switch-recovery\" ]; then while [ ! -f \"$WRQ_ROOT/versions/999.0.0/failed\" ] && kill -0 \"$PPID\" 2>/dev/null; do sleep 0.01; done; fi\nif [ -f \"$WRQ_ROOT/slow-docker\" ]; then sleep 0.5; fi\nif [ -n \"${{WRQ_TEST_SLOW_INVENTORY:-}}\" ] && [ \"$1\" = image ]; then exec sh \"$WRQ_TEST_SLOW_INVENTORY\" {program} \"$@\"; fi\nexec {program} \"$@\"\n");
        fs::write(root.join("bin/docker"), shim).unwrap();
        fs::set_permissions(root.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
        let bin_path = format!(
            "{}:{}",
            root.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        fs::write(root.join("host.toml"), config).unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), "state/\nbin/\n*.log\n").unwrap();
        fs::write(
            root.join("compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /work\n",
        )
        .unwrap();
        let log = fs::File::create(root.join("server.log")).unwrap();
        let mut server = Command::new(env!("CARGO_BIN_EXE_wrq"));
        if scenario_deadline.is_some() {
            server.stdin(Stdio::piped());
        }
        let slow_inventory = extra.iter().any(|(k, _)| *k == "WRQ_TEST_SLOW_INVENTORY");
        if let Some(fake) = &docker {
            if slow_inventory {
                server.env("WRQ_CONTAINER_SOCKET", "");
            } else {
                server.env("WRQ_CONTAINER_SOCKET", fake.socket());
            }
            server.env("WRQ_CGROUP_ROOT", fake.cgroup_root());
            let sup = root.join("bin/wrq-supervisor");
            let _ = fs::create_dir_all(root.join("bin"));
            fs::write(
                &sup,
                format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_wrq")),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&sup, fs::Permissions::from_mode(0o755)).unwrap();
            }
            server.env("WRQ_SUPERVISOR_BIN", &sup);
        }
        // Fixture restart and reload assertions address the service PID, not the image launcher.
        let server = server
            .env("WRQ_LAUNCHER_CHILD", "1")
            .args(["serve", "--config"])
            .arg(root.join("host.toml"))
            .args([
                "--host",
                &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
            ])
            .env("WRQ_ROOT", root.join("state"))
            .env("WRQ_TEST_BIN", env!("CARGO_BIN_EXE_wrq"))
            .env("PATH", &bin_path)
            // As the runner image sets them (docs/pve-operator.md): Podman has no BuildKit, and a job
            // may build FROM an image that only the daemon has (wrq's CI image).
            .env("DOCKER_BUILDKIT", "0")
            .env("COMPOSE_BAKE", "false")
            .env("WRQ_RECONNECT_SECS", reconnect_secs)
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .envs(extra.iter().copied())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let fixture = Self {
            dir,
            server,
            bin_path,
            reconnect_secs,
            scenario_deadline,
            docker,
        };
        fixture.wait_ready();
        fixture
    }
    fn wait_ready(&self) {
        let start = Instant::now();
        loop {
            let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
            // Ready is reconciled: a service that still says recovering has not settled its jobs.
            if output.status.success()
                && !String::from_utf8_lossy(&output.stderr).contains("recovering")
                && serde_json::from_slice::<serde_json::Value>(&output.stdout).is_ok()
            {
                break;
            }
            assert!(
                Instant::now()
                    < self
                        .scenario_deadline
                        .unwrap_or(start + Duration::from_secs(120)),
                "service did not start: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }
    fn root(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap()
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
        command
            .args(args)
            .current_dir(self.root())
            .env("WRQ_ROOT", self.root().join("state"))
            .env_remove("WRQ_URL")
            .env_remove("WRQ_CONTEXT")
            .env("XDG_CONFIG_HOME", self.root().join("config-isolated"))
            .env("WRQ_TEST_BIN", env!("CARGO_BIN_EXE_wrq"))
            .env("PATH", &self.bin_path)
            .env("DOCKER_BUILDKIT", "0")
            .env("COMPOSE_BAKE", "false")
            .env("WRQ_POLL_MS", "50")
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .env("WRQ_PROGRESS_SECS", "0")
            .env("WRQ_RECONNECT_SECS", "2");
        if let Some(fake) = &self.docker {
            command
                .env("WRQ_CONTAINER_SOCKET", fake.socket())
                .env("WRQ_CGROUP_ROOT", fake.cgroup_root())
                .env("WRQ_SUPERVISOR_BIN", self.root().join("bin/wrq-supervisor"));
        }
        if let Some(deadline) = self.scenario_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "before {args:?}: {}", self.log());
            command
                .env("WRQ_CALL_SECS", remaining.as_secs().clamp(1, 2).to_string())
                .env("WRQ_RECONNECT_SECS", "0");
        }
        command
    }
    fn enable_slow_client(&self) {
        fs::write(self.root().join("state/slow-client"), "").unwrap();
    }
    fn disable_slow_client(&self) {
        fs::remove_file(self.root().join("state/slow-client")).unwrap();
    }
    fn wait_for_slow_calls(&self, count: usize) {
        let started = Instant::now();
        loop {
            let calls =
                fs::read_to_string(self.root().join("state/slow-client-calls")).unwrap_or_default();
            if calls.lines().count() >= count {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "too few slow calls: {calls}"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    fn job(&self, script: &str, timeout: &str) {
        fs::write(self.root().join(".wrq.toml"), format!("[jobs.gate]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='{timeout}'\ncompose='compose.yml'\nservice='job'\ncommand=['sh','-c',{}]\n", serde_json::to_string(script).unwrap())).unwrap();
    }
    fn submit(&self) -> String {
        let output = self.cmd(&["submit", "gate"]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
    /// Prepare the same container job as `submit`, for writing directly to the handoff socket.
    fn handoff_submission(&self) -> Request {
        use base64::{engine::general_purpose::STANDARD, Engine};

        let root = self.root();
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        archive
            .append_path_with_name(root.join("compose.yml"), "compose.yml")
            .unwrap();
        let mut request = Request::new("submit");
        request.submission = Some(wrq_coordinator::Submission {
            id: uuid::Uuid::new_v4().simple().to_string(),
            source: wrq_coordinator::Source {
                project: "switch-test".into(),
                worktree: root.display().to_string(),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            job_file: fs::read_to_string(root.join(".wrq.toml")).unwrap(),
            name: "gate".into(),
            args: Vec::new(),
            archive: STANDARD.encode(archive.into_inner().unwrap().finish().unwrap()),
            lease: None,
            lease_window_ms: None,
            rerun_on_loss: false,
            critical: false,
            no_cache: false,
            tla: None,
            expect_source_sha256: None,
        });
        request
    }
    /// Kill the job's container for memory, as the kernel would, once it runs on the fake.
    fn kill_for_memory(&self) {
        let fake = self.docker.as_ref().unwrap();
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        let start = Instant::now();
        let id = loop {
            let running = fake.docker(&["ps", "--quiet", "--filter", &host]).text();
            if let Some(id) = running.lines().next() {
                break id.to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(60), "no job ran");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        };
        fake.kill_for_memory(&id);
    }
    fn per_run_volume(&self) {
        let path = self.root().join("compose.yml");
        let compose = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            format!("{compose}    volumes: [scratch:/scratch]\nvolumes:\n  scratch: {{}}\n"),
        )
        .unwrap();
    }
    fn docker_ok(&self, args: &[&str]) -> String {
        if let Some(fake) = &self.docker {
            let reply = fake.docker(args);
            assert_eq!(reply.code, 0, "docker {args:?}: {}", reply.stderr);
            return reply.text();
        }
        let output = Command::new("timeout")
            .args(["600", "docker"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "docker {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    fn assert_resources(&self, present: bool) {
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        for kind in ["container", "network", "volume"] {
            let mut args = vec![
                kind,
                "ls",
                "--quiet",
                "--filter",
                &host,
                "--filter",
                "label=wrq.job",
            ];
            if kind == "container" {
                args.push("--all");
            }
            let stdout = self.docker_ok(&args);
            assert_eq!(
                !stdout.trim().is_empty(),
                present,
                "unexpected {kind} resources: {stdout}"
            );
        }
    }
    fn signal(child: &Child, signal: &str) {
        assert!(Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap()
            .success());
    }
    fn restart(&mut self) {
        Self::signal(&self.server, "-KILL");
        assert!(!self.server.wait().unwrap().success());
        self.start_server();
    }
    fn start_server(&mut self) {
        self.spawn_server();
        self.wait_ready();
    }
    /// Start the service and return at once, before it answers.
    fn spawn_server(&mut self) {
        self.spawn_server_as(true);
    }

    fn spawn_server_as(&mut self, launcher_child: bool) {
        self.spawn_server_with_address(launcher_child, "127.0.0.1:0");
    }

    fn spawn_server_with_address(&mut self, launcher_child: bool, address: &str) {
        let root = self.root();
        let log = fs::OpenOptions::new()
            .append(true)
            .open(root.join("server.log"))
            .unwrap();
        let mut command = self.cmd(&[
            "serve",
            "--config",
            "host.toml",
            "--host",
            &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
        ]);
        // Most fixtures signal and inspect the service PID directly.
        if launcher_child {
            command.env("WRQ_LAUNCHER_CHILD", "1");
        }
        self.server = command
            .env("WRQ_HTTP_ADDR", address)
            .env("WRQ_RECONNECT_SECS", self.reconnect_secs)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
    }
}

fn tla_submit_wait_cache_and_restart(cases: &[(&str, &str, i32, &str)]) {
    let rev = include_str!("../../../just/deps/tlx.rev").trim();
    let mut fixture = Fixture::with_host(&format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='{rev}'"));
    let _ = fixture.docker.as_ref().unwrap().tla_image(None);
    fs::create_dir(fixture.root().join("model")).unwrap();
    fs::write(
        fixture.root().join("model/Tiny.tla"),
        include_str!("../../wrq-runner/tests/fixtures/tla/Tiny.tla"),
    )
    .unwrap();
    fs::write(
        fixture.root().join(".wrq.toml"),
        "[jobs.gate]\nkind='tla'\nmodel_dir='model'\nspec='Tiny'\ncfgs=['tiny.cfg']",
    )
    .unwrap();
    for &(header, invariant, code, text) in cases {
        fs::write(
            fixture.root().join("model/tiny.cfg"),
            format!("{header}INIT Init\nNEXT Next\nINVARIANT {invariant}\n"),
        )
        .unwrap();
        let id = fixture.submit();
        let output = fixture.cmd(&["wait", &id]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains(text));
        let attempts = fixture.root().join("state/attempts");
        let before = wrq_runner::read_attempt_readonly(&attempts, &id)
            .unwrap()
            .unwrap();
        assert_eq!(fixture.submit(), id);
        assert_eq!(
            wrq_runner::read_attempt_readonly(&attempts, &id)
                .unwrap()
                .unwrap(),
            before
        );
    }
    fixture.restart();
    fixture.assert_resources(false);
    // New submissions must still run after recovery.
    fs::write(
        fixture.root().join("model/tiny.cfg"),
        "\\* must fail Safe\nINIT Init\nNEXT Next\nINVARIANT Safe\n",
    )
    .unwrap();
    let id = fixture.submit();
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(1)
    );
    let output = fixture.cmd(&["status", "--json"]).output().unwrap();
    assert!(output.status.success());
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(jobs.as_array().unwrap().len(), cases.len() + 1);
    assert!(jobs.as_array().unwrap().iter().all(|job| job
        .pointer("/attempt/facts/tla/counts/generated")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|count| count > 0)));
}

#[test]
fn docker_tla_submit_wait_cache_and_restart() {
    tla_submit_wait_cache_and_restart(&[("", "Safe", 0, "passed")]);
}

#[test]
fn docker_tla_expected_failure_cache_and_restart() {
    tla_submit_wait_cache_and_restart(&[("\\* must fail Bad\n", "Bad", 0, "passed")]);
}

#[test]
fn docker_tla_unexpected_result_cache_and_restart() {
    tla_submit_wait_cache_and_restart(&[("", "Bad", 1, "unexpected result")]);
}

impl Drop for Fixture {
    fn drop(&mut self) {
        Self::signal(&self.server, "-TERM");
        if self.scenario_deadline.is_some() {
            let stop_by = Instant::now() + Duration::from_secs(1);
            while self.server.try_wait().unwrap().is_none() {
                if Instant::now() >= stop_by {
                    self.server.kill().unwrap();
                    break;
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        let stopped = self.server.wait().unwrap();
        let root = self.root();
        owned::remove_runner_objects(
            &root.join("state/attempts"),
            &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
        );
        if root.join("state/builds").exists() {
            self.clean_build_images();
        }
        assert!(
            stopped.success() || (self.scenario_deadline.is_some() && std::thread::panicking()),
            "{}",
            fs::read_to_string(root.join("server.log")).unwrap()
        );
    }
}

#[test]
fn commands_are_available_and_usage_faults_are_64() {
    for verb in [
        "run", "submit", "wait", "status", "ls", "cancel", "priority", "queue", "vm", "serve",
        "reload",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args([verb, "--help"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{verb}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("unknown")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
}

#[test]
fn docker_priority_updates_queued_job_and_survives_restart() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let path = fixture.root().join(".wrq.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("cpus=1", "cpus=2"),
    )
    .unwrap();
    let first = fixture.submit();
    let started = Instant::now();
    loop {
        let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        if jobs.iter().find(|job| job["id"] == first).unwrap()["attempt"]["last_output_ms"]
            .is_number()
        {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    let second = fixture.submit();
    let output = fixture.cmd(&["priority", &second, "75"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{second} priority 75\n")
    );
    fixture.restart();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        jobs.iter().find(|job| job["id"] == second).unwrap()["priority"],
        75
    );
    for id in [first, second] {
        assert!(fixture
            .cmd(&["cancel", &id])
            .output()
            .unwrap()
            .status
            .success());
        let output = fixture.cmd(&["wait", &id]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(130),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn docker_acceptance_2_failure_replay_and_scope() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("echo hello; echo problem >&2; exit 23", "30s");
    let id = fixture.submit();
    for _ in 0..2 {
        let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(23),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"hello\n");
        assert!(String::from_utf8_lossy(&output.stderr).contains("problem\n"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("failed (exit 23)"));
        fixture.assert_resources(false);
    }
    let output = fixture.cmd(&["status", "--json"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(fixture.cmd(&["ls"]).output().unwrap().status.success());
    let attempts = fixture.root().join("state/attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, &id).unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, &id).unwrap();
    let path = attempts.join(&id).join("state.json");
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(70)
    );
    fs::create_dir_all(&path).unwrap();
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(70)
    );
    let output = fixture.cmd(&["wait", "unknown-job"]).output().unwrap();
    assert_eq!(output.status.code(), Some(64));
}

#[test]
fn docker_acceptance_2_exit_codes_and_output() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("echo ok", "30s");
    let output = fixture
        .cmd(&["run", "gate", "--", "extra"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"ok\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("passed"));
    fixture.assert_resources(false);
    fixture.job("exit 137", "30s");
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.status.code(), Some(137));
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed (exit 137)"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("resubmit with a higher limit"));
    fixture.assert_resources(false);
    fixture.job("printf no-newline; printf err >&2", "30s");
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.stdout, b"no-newline");
    assert!(String::from_utf8_lossy(&output.stderr).contains("err\nwrq: job"));
    fixture.assert_resources(false);
}

#[test]
fn docker_acceptance_2_memory_and_timeout() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    // The test kills the job for memory, as the kernel would; the kernel's own kill is in e2e.
    fixture.job("while :; do sleep 1; done", "30s");
    let run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    fixture.kill_for_memory();
    let output = run.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(137),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("resubmit with a higher limit"));
    fixture.assert_resources(false);
    // This case exercises the timeout; the sleeping job cannot finish before its short limit.
    fixture.job("sleep 20", "1s");
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(124),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("timeout"));
    fixture.assert_resources(false);
}

#[test]
fn docker_acceptance_2_cancel_error_and_version_skew() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    assert!(fixture.cmd(&["cancel"]).output().unwrap().status.success());
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
    fixture.assert_resources(false);
    fixture.job("echo unused", "30s");
    fs::write(
        fixture.root().join("compose.yml"),
        "services:\n  job:\n    image: invalid.invalid/wrq/no-such-image:missing\n",
    )
    .unwrap();
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(70),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("error:"));
    fixture.assert_resources(false);
    // vm rejects version skew and malformed requests without killing the service.
    let mut request = Request::new("ls");
    request.version = 99;
    let mut child = fixture
        .cmd(&["vm", "ls"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::to_string(&request).unwrap()
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("update the coordinator"));
}

#[test]
fn source_and_declaration_faults_are_usage_errors() {
    let fixture = Fixture::new();
    for (text, name, expected) in [
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']",
            "model",
            "use submit and wait",
        ),
        ("[jobs.model]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']", "model", "use submit and wait"),
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']",
            "unknown",
            "no job",
        ),
        ("[jobs.bad]\nkind='container'", "bad", "missing"),
    ] {
        fs::write(fixture.root().join(".wrq.toml"), text).unwrap();
        let output = fixture.cmd(&["run", name]).output().unwrap();
        assert_eq!(output.status.code(), Some(64));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
    fs::remove_file(fixture.root().join(".wrq.toml")).unwrap();
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no .wrq.toml"));
    fixture.job("echo explicit", "30s");
    fs::rename(
        fixture.root().join(".wrq.toml"),
        fixture.root().join("explicit.toml"),
    )
    .unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"explicit\n");
    fs::write(fixture.root().join("compose.yml"), "services: {}\n").unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no service `job`"));
    // A declared sidecar the job does not start is a fault in the declaration.
    let mut declaration = fs::read_to_string(fixture.root().join("explicit.toml")).unwrap();
    declaration.push_str("\n[jobs.gate.sidecars.db]\n");
    fs::write(fixture.root().join("explicit.toml"), declaration).unwrap();
    fs::write(fixture.root().join("compose.yml"), "services: {job: {}}\n").unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("sidecars.db"));
    // No wait: the fault, not the retry for the coordinator, is what this call checks.
    let output = fixture
        .cmd(&["ls", "--all"])
        .env("WRQ_CONTEXT", "unused")
        .env("WRQ_ROOT", fixture.root().join("absent"))
        .env("WRQ_RECONNECT_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(69));
}

#[test]
fn docker_acceptance_2_interrupt_cancels_run_and_cleans_by_label() {
    let fixture = Fixture::new();
    fixture.per_run_volume();
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fixture.assert_resources(true);
    Fixture::signal(&run, "-INT");
    assert_eq!(run.wait_with_output().unwrap().status.code(), Some(130));
    // Interrupt delivers cancellation; wait observes its asynchronous stop and cleanup.
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    assert!(output.status.success());
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let interrupted = jobs[0]["id"].as_str().unwrap();
    let output = fixture.cmd(&["wait", interrupted]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
    fixture.assert_resources(false);
    let id = fixture.submit();
    let mut wait = fixture
        .cmd(&["wait", &id])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    Fixture::signal(&wait, "-TERM");
    assert_eq!(wait.wait_with_output().unwrap().status.code(), Some(130));
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(jobs
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == id && job["outcome"].is_null()));
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(130)
    );
    fixture.assert_resources(false);
}

#[test]
fn submit_preserves_rerun_on_loss_from_container_and_model_job_files() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let requests_file = root.join("vm-requests.jsonl");
    assert!(Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    fs::write(root.join("Spec.tla"), "---- MODULE Spec ----\n====\n").unwrap();
    fs::write(root.join("Spec.cfg"), "INIT Init\nNEXT Next\n").unwrap();
    fs::write(root.join("model.qnt"), "module Model {}\n").unwrap();
    fs::write(
        root.join(".wrq.toml"),
        r#"
[jobs.gate]
kind = 'container'
rerun_on_loss = true
cpus = 1
memory = '32MiB'
timeout = '10s'
compose = 'compose.yml'
service = 'job'

[jobs.tla]
kind = 'tla'
rerun_on_loss = true
spec = 'Spec'
cfgs = ['Spec.cfg']

[jobs.quint]
kind = 'quint'
rerun_on_loss = true
model = 'model.qnt'
module = 'Model'
init = 'init'
step = 'step'
invariants = ['Safe']
"#,
    )
    .unwrap();
    let mut reply = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    };
    let submit_reply = root.join("reply-submit.json");
    fs::write(&submit_reply, serde_json::to_string(&reply).unwrap()).unwrap();
    reply.tla_policy = Some(wrq_core::TlaPolicy {
        tlx_rev: Some("fixture".into()),
        ..Default::default()
    });
    let caps_reply = root.join("reply-capabilities.json");
    fs::write(&caps_reply, serde_json::to_string(&reply).unwrap()).unwrap();
    let shim = bin.join("docker");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nline=$(cat)\nprintf '%s\\n' \"$line\" >> '{}'\ncase \"$*\" in\n  *capabilities*) cat '{}' ;;\n  *) cat '{}' ;;\nesac\n",
            requests_file.display(),
            caps_reply.display(),
            submit_reply.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let shim_path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    for name in ["gate", "tla", "quint"] {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["submit", name])
            .current_dir(root)
            .env("PATH", &shim_path)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env_remove("WRQ_CONTEXT")
            .env_remove("WRQ_URL")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let submissions: Vec<_> = fs::read_to_string(&requests_file)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Request>(line).unwrap().submission)
        .collect();
    assert_eq!(
        submissions
            .iter()
            .map(|input| input.name.as_str())
            .collect::<Vec<_>>(),
        ["gate", "tla", "quint"]
    );
    for input in submissions {
        assert!(input.rerun_on_loss, "{} lost its opt-in", input.name);
        assert!(
            !input.job_file.contains("rerun_on_loss"),
            "{} leaked the new key into legacy TOML",
            input.name
        );
        wrq_core::JobFile::parse(&input.job_file).unwrap();
    }
}

#[test]
fn model_submit_http_exec_output_exit_parity() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address: &'static str =
        Box::leak(socket.local_addr().unwrap().to_string().into_boxed_str());
    drop(socket);
    let fixture = Fixture::with_env("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='abc'", "8", &[("WRQ_HTTP_ADDR", address)]);
    let config = fixture.root().join("config/wrq");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    fs::write(
        fixture.root().join("Spec.tla"),
        "---- MODULE Spec ----\n====\n",
    )
    .unwrap();
    fs::write(fixture.root().join("one.cfg"), "INIT Init\nNEXT Next\n").unwrap();
    fs::write(
        fixture.root().join("two.cfg"),
        "INIT Init\nNEXT Next\nINVARIANT Safe\n",
    )
    .unwrap();
    fs::write(fixture.root().join("model.qnt"), "module Model {}\n").unwrap();
    fs::write(fixture.root().join(".wrq.toml"), "[jobs.tla]\nkind='tla'\nspec='Spec'\ncfgs=['one.cfg','two.cfg']\n[jobs.quint]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']\n").unwrap();
    let blocked = fixture.root().join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    fs::write(blocked.join("docker"), "#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(blocked.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["tla", "quint"] {
        let http_error = fixture
            .cmd(&["submit", name, "--size", "big"])
            .env(
                "PATH",
                format!("{}:{}", blocked.display(), fixture.bin_path),
            )
            .env("XDG_CONFIG_HOME", fixture.root().join("config"))
            .output()
            .unwrap();
        let exec_error = fixture
            .cmd(&["submit", name, "--size", "big"])
            .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
            .output()
            .unwrap();
        assert!(!http_error.status.success());
        assert_eq!(http_error.status.code(), exec_error.status.code());
        assert_eq!(http_error.stdout, exec_error.stdout);
        assert_eq!(http_error.stderr, exec_error.stderr);
        let http = fixture
            .cmd(&["submit", name])
            .env(
                "PATH",
                format!("{}:{}", blocked.display(), fixture.bin_path),
            )
            .env("XDG_CONFIG_HOME", fixture.root().join("config"))
            .output()
            .unwrap();
        let exec = fixture
            .cmd(&["submit", name])
            .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
            .output()
            .unwrap();
        assert_eq!(
            http.status.code(),
            exec.status.code(),
            "{}",
            String::from_utf8_lossy(&http.stderr)
        );
        assert!(
            http.status.success(),
            "{}",
            String::from_utf8_lossy(&http.stderr)
        );
        assert_eq!(http.stdout, exec.stdout);
        assert_eq!(http.stderr, exec.stderr);
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_address = dead.local_addr().unwrap();
        drop(dead);
        fs::write(
            config.join("config.toml"),
            format!("url = 'http://{dead_address}'\n"),
        )
        .unwrap();
        let fallback = fixture
            .cmd(&["submit", name])
            .env("XDG_CONFIG_HOME", fixture.root().join("config"))
            .output()
            .unwrap();
        assert_eq!(fallback.status.code(), exec.status.code());
        assert_eq!(fallback.stdout, exec.stdout);
        fs::write(
            config.join("config.toml"),
            format!("url = 'http://{address}'\n"),
        )
        .unwrap();
        for id in String::from_utf8(http.stdout).unwrap().lines() {
            assert!(fixture
                .cmd(&["cancel", id])
                .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
                .output()
                .unwrap()
                .status
                .success());
        }
    }
}

#[test]
fn submit_http_matches_exec_and_down_address_falls_back() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address: &'static str =
        Box::leak(socket.local_addr().unwrap().to_string().into_boxed_str());
    drop(socket);
    let fixture = Fixture::with_env(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "8",
        &[("WRQ_HTTP_ADDR", address)],
    );
    fixture.job("sleep 30", "2m");
    let config = fixture.root().join("config/wrq");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let blocked = fixture.root().join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    fs::write(blocked.join("docker"), "#!/bin/sh\nexit 99\n").unwrap();
    fs::set_permissions(blocked.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    let http = fixture
        .cmd(&["submit", "gate"])
        .env("XDG_CONFIG_HOME", fixture.root().join("config"))
        .env("PATH", format!("{}:/usr/bin:/bin", blocked.display()))
        .output()
        .unwrap();
    assert!(
        http.status.success(),
        "{}",
        String::from_utf8_lossy(&http.stderr)
    );
    let exec = fixture
        .cmd(&["submit", "gate"])
        .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
        .output()
        .unwrap();
    assert!(
        exec.status.success(),
        "{}",
        String::from_utf8_lossy(&exec.stderr)
    );
    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_address = dead.local_addr().unwrap();
    drop(dead);
    fs::write(
        config.join("config.toml"),
        format!("url = 'http://{dead_address}'\n"),
    )
    .unwrap();
    let fallback = fixture
        .cmd(&["submit", "gate"])
        .env("XDG_CONFIG_HOME", fixture.root().join("config"))
        .output()
        .unwrap();
    assert!(
        fallback.status.success(),
        "{}",
        String::from_utf8_lossy(&fallback.stderr)
    );
    let listing = fixture
        .cmd(&["status", "--all", "--json"])
        .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
        .output()
        .unwrap();
    assert!(
        listing.status.success(),
        "{}",
        String::from_utf8_lossy(&listing.stderr)
    );
    let jobs: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    let http_id = String::from_utf8_lossy(&http.stdout);
    let exec_id = String::from_utf8_lossy(&exec.stdout);
    let find = |id: &str| {
        jobs.as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id.trim())
            .unwrap()
    };
    for key in ["name", "source", "args", "job_file", "tree"] {
        assert_eq!(find(&http_id)[key], find(&exec_id)[key], "{key}");
    }
    for output in [http, exec, fallback] {
        let id = String::from_utf8(output.stdout).unwrap();
        let status = fixture
            .cmd(&["cancel", id.trim()])
            .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the proxy and retry form one acceptance test"
)]
fn submit_http_retries_a_cut_response_with_the_same_id() {
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address: &'static str = Box::leak(
        reservation
            .local_addr()
            .unwrap()
            .to_string()
            .into_boxed_str(),
    );
    drop(reservation);
    let fixture = Fixture::with_env(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "8",
        &[("WRQ_HTTP_ADDR", address)],
    );
    fixture.job("sleep 30", "2m");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = listener.local_addr().unwrap();
    let config = fixture.root().join("config/wrq");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!("url = 'http://{proxy}'\n"),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for attempt in 0..2 {
            let (client, _) = listener.accept().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(client);
            let mut head = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if head.is_empty() {
                    paths.push(line.clone());
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                if line == "\r\n" {
                    head.extend_from_slice(b"Connection: close\r\n\r\n");
                    break;
                }
                head.extend_from_slice(line.as_bytes());
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let mut upstream = std::net::TcpStream::connect(address).unwrap();
            upstream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            upstream.write_all(&head).unwrap();
            upstream.write_all(&body).unwrap();
            let mut response = Vec::new();
            upstream.read_to_end(&mut response).unwrap();
            assert!(
                response.starts_with(b"HTTP/1.1 200") || response.starts_with(b"HTTP/1.0 200"),
                "{}",
                String::from_utf8_lossy(&response)
            );
            if attempt == 1 {
                reader.get_mut().write_all(&response).unwrap();
            }
        }
        assert_eq!(paths[0], paths[1]);
    });
    let output = fixture
        .cmd(&["submit", "gate"])
        .env("XDG_CONFIG_HOME", fixture.root().join("config"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    thread.join().unwrap();
    let id = String::from_utf8(output.stdout).unwrap();
    let listing = fixture
        .cmd(&["status", "--all", "--json"])
        .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
        .output()
        .unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    assert_eq!(
        jobs.as_array()
            .unwrap()
            .iter()
            .filter(|job| job["id"] == id.trim())
            .count(),
        1
    );
    assert!(fixture
        .cmd(&["cancel", id.trim()])
        .env("XDG_CONFIG_HOME", fixture.root().join("no-config"))
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn docker_reconnect_resumes_logs_after_retry() {
    reconnect_resumes_logs(false);
}

fn reconnect_resumes_logs(long_window: bool) {
    let mut fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "300",
    );
    fixture.job(
        "echo first; until test -f /release; do sleep 0.1; done; echo second",
        "300s",
    );
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_RECONNECT_SECS", "300")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let mut stderr = BufReader::new(run.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
        if line.contains("reconnecting") {
            break;
        }
    }
    let drain = std::thread::spawn(move || {
        let mut remaining = String::new();
        stderr.read_to_string(&mut remaining).unwrap();
        remaining
    });
    if long_window {
        // The old 8–10 second windows must not limit reconnection.
        wrq_runner::clock::sleep_blocking(Duration::from_secs(11));
    } else {
        let start = Instant::now();
        loop {
            let attempts = fs::read_to_string(fixture.root().join("state/reconnect-attempts"))
                .unwrap_or_default();
            if attempts.lines().count() >= 2 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "no retry observed"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    fixture.start_server();
    let host = format!(
        "label=wrq.host=client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let id = fixture.docker_ok(&["ps", "--quiet", "--filter", &host]);
    fixture.docker_ok(&["exec", id.trim(), "touch", "/release"]);
    let output = run.wait_with_output().unwrap();
    let stderr = drain.join().unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(output.stdout, b"second\n");
}

// Slow connection failures (not call deadlines) still let a foreground client reconnect.
#[test]
fn slow_connection_failures_keep_the_foreground_job_alive() {
    // This test concerns slow calls, not the host's free-disk admission floor.
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "4",
    );
    fixture.job(
        "echo first; until test -f /release; do sleep 0.1; done; echo second",
        "300s",
    );
    let mut run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fixture.enable_slow_client();
    fixture.wait_for_slow_calls(3);
    fixture.disable_slow_client();
    let fake = fixture.docker.as_ref().unwrap();
    let host = format!(
        "label=wrq.host=client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let ids = fake.docker(&["ps", "--quiet", "--filter", &host]).text();
    assert_ne!(ids.trim(), "");
    assert_eq!(
        fake.docker(&["exec", ids.trim(), "touch", "/release"]).code,
        0
    );
    let output = run.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"second\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("reconnecting"));
}

#[test]
fn missed_foreground_wait_reply_leaves_the_job_running() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "30",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let bin = fixture.root().join("wait-shim");
    fs::create_dir(&bin).unwrap();
    let shim = bin.join("docker");
    fs::write(&shim, format!("#!/bin/sh\nif [ \"$8\" = wait ] && rm miss-wait 2>/dev/null; then exec sleep 3; fi\nif [ \"$8\" = cancel ]; then touch sent-cancel; fi\nexec '{}/docker' \"$@\"\n", fixture.root().join("bin").display())).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("PATH", format!("{}:{}", bin.display(), fixture.bin_path))
        .env("WRQ_CALL_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fs::write(fixture.root().join("miss-wait"), "").unwrap();
    let output = run.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(69), "{stderr}");
    assert!(
        stderr.contains("Docker exec did not answer within 1 s"),
        "{stderr}"
    );
    assert!(
        !fixture.root().join("sent-cancel").exists(),
        "the next exec could cancel the Job"
    );
    let listed = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    assert_eq!(fixture.phase(id), "Running");
    assert!(fixture
        .cmd(&["cancel", id])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn failed_calls_outlast_the_reconnect_window_and_cancel_the_job() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "1",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    // Exercise expiry using the fixture's short service grace, as with a legacy submission.
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    run.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let output = run.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(69));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("disconnected"), "{stderr}");
    let count = stderr
        .split(" failed calls")
        .next()
        .unwrap()
        .split_whitespace()
        .last()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(count >= 2, "{stderr}");
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    let output = fixture.cmd(&["wait", id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn docker_abandoned_foreground_lease_expires() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "2",
    );
    let mut first = [0; 6];
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    Fixture::signal(&run, "-KILL");
    run.wait().unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["outcome"].is_null())
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let output = fixture.cmd(&["wait", id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn docker_interrupt_while_disconnected_keeps_interrupt_code_and_expires_lease() {
    // Use the short service grace so we can observe expiry after a failed cancel.
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "2",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    run.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let mut stderr = BufReader::new(run.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
        if line.contains("reconnecting") {
            break;
        }
    }
    Fixture::signal(&run, "-INT");
    assert_eq!(run.wait().unwrap().code(), Some(130));
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    assert_eq!(
        fixture.cmd(&["wait", id]).output().unwrap().status.code(),
        Some(130)
    );
}

fn hold_container_removal(fixture: &Fixture) {
    let state = fixture.root().join("state");
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, op| {
            if op.starts_with("remove_container ") {
                let _ = fs::write(state.join("removal-started"), "");
                for _ in 0..150 {
                    if state.join("release-removal").exists() {
                        break;
                    }
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
                }
            }
            None
        });
}

#[test]
fn restart_reports_cleanup_while_removal_is_held() {
    use wrq_coordinator::Store;

    let mut fixture = Fixture::new();
    fixture.job("echo live; sleep 300", "30s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    let root = fixture.root();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let state = root.join("state");
    let store = wrq_coordinator::SqliteStore::open(&state.join("state.sqlite")).unwrap();
    let saved = store.load().unwrap().unwrap();
    assert_eq!(saved.jobs[&id].phase, wrq_runner::Phase::Running);
    assert!(!saved.jobs[&id].cleaning_up);
    assert_eq!(saved.ledger.running().len(), 1);
    drop(store);

    // Persist the runner's end, as if it exited between recording it and publishing the view.
    let fake = fixture.docker.as_ref().unwrap();
    let container = fake
        .docker(&["ps", "--quiet", "--filter", &format!("label=wrq.job={id}")])
        .text();
    assert!(!container.trim().is_empty());
    let stopped = fake.docker(&["stop", "--time", "0", container.trim()]);
    assert_eq!(stopped.code, 0, "{stopped:?}");
    let attempts = state.join("attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let mut ended = wrq_runner::AttemptStore::load_attempt(&db, &id)
        .unwrap()
        .unwrap();
    ended.phase = wrq_runner::Phase::Ended;
    ended.outcome = Some(wrq_runner::Outcome::Passed);
    ended.ended_ms = Some(ended.started_ms + 1);
    assert!(!ended.cleaned);
    wrq_runner::AttemptStore::save_attempt(&db, &ended, ended.started_ms + 1).unwrap();
    hold_container_removal(&fixture);
    fixture.spawn_server();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut output = String::new();
    while Instant::now() < deadline {
        if state.join("removal-started").is_file() {
            let listed = fixture.cmd(&["ls"]).output().unwrap();
            output = String::from_utf8_lossy(&listed.stdout).into_owned();
            if output.contains("Cleaning up") {
                break;
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let blocked = wrq_runner::read_attempt_readonly(&attempts, &id)
        .unwrap()
        .unwrap();
    let saved = wrq_coordinator::SqliteStore::open(&state.join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    fs::write(state.join("release-removal"), "").unwrap();
    assert!(fixture
        .cmd(&["wait", &id])
        .output()
        .unwrap()
        .status
        .success());
    assert!(state.join("removal-started").is_file(), "{}", fixture.log());
    assert!(!blocked.cleaned);
    assert_eq!(saved.ledger.running().len(), 1);
    assert!(
        output.contains("Cleaning up"),
        "{output}: {}",
        fixture.log()
    );
}

#[test]
fn slow_teardown_is_reported_as_cleaning_up_before_removal_finishes() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let fixture = Fixture::with_env(Fixture::DEFAULT_HOST, "2", &[("WRQ_HTTP_ADDR", &address)]);
    let root = fixture.root();
    let http_config = root.join("config-http");
    fs::create_dir_all(http_config.join("wrq")).unwrap();
    fs::write(
        http_config.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    hold_container_removal(&fixture);
    fixture.job("exit 23", "30s");
    let id = fixture.submit();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut responses = Vec::new();
    while Instant::now() < deadline {
        if root.join("state/removal-started").is_file() {
            responses = ["status", "ls"]
                .into_iter()
                .flat_map(|verb| [(verb, false), (verb, true)])
                .map(|(verb, http)| {
                    let mut cmd = fixture.cmd(&[verb]);
                    if verb == "status" {
                        cmd.arg(&id);
                    }
                    cmd.env("WRQ_TIMING", "1");
                    if http {
                        cmd.env("XDG_CONFIG_HOME", &http_config);
                    }
                    let output = cmd.output().unwrap();
                    (verb, http, output)
                })
                .collect();
            if responses.iter().all(|(_, _, output)| {
                String::from_utf8_lossy(&output.stdout).contains("Cleaning up")
            }) {
                break;
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let saved: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&root.join("state/attempts"), &id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let get = |path: &str| {
        ureq::get(&format!("http://{address}{path}"))
            .timeout(Duration::from_secs(1))
            .call()
            .and_then(|response| response.into_string().map_err(Into::into))
    };
    let page = get("/api/v1/jobs");
    let detail = get(&format!("/api/v1/jobs/{id}"));
    let status = get(&format!("/api/v1/client/status?id={id}"));
    let ls = get(&format!("/api/v1/client/ls?id={id}"));
    fs::write(root.join("state/release-removal"), "").unwrap();
    let verdict = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(verdict.status.code(), Some(23));
    assert_eq!(saved["phase"], "Ended");
    assert_eq!(saved["cleaned"], false);
    assert_eq!(responses.len(), 4, "{}", fixture.log());
    for (verb, http, output) in responses {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.contains(&format!("GET /api/v1/client/{verb}")),
            http,
            "{stderr}"
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("Cleaning up"), "{text}");
        assert!(!text.contains("no reading"), "{text}");
    }
    let page = page.unwrap();
    let detail = detail.unwrap();
    assert_previous_cleanup_wire(&id, &status.unwrap(), &ls.unwrap(), &page, &detail);
    let page: serde_json::Value = serde_json::from_str(&page).unwrap();
    let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
    for view in [&page[0], &detail] {
        assert_eq!(view["id"], id);
        assert_eq!(view["state"], "stopping");
        assert_eq!(view["cleaning_up"], true);
        assert!(view.get("cpu_reading_reason").is_none());
    }
    let detail: serde_json::Value =
        serde_json::from_str(&get(&format!("/api/v1/jobs/{id}")).unwrap()).unwrap();
    assert_eq!(detail["state"], "ended");
    assert!(detail.get("cleaning_up").is_none());
}

// Projections of the required phase and identity fields of the legacy
// ClientJob, ClientJobSummary, JobListRecord, and JobDetail. Like those
// generated readers, these fixtures ignore unknown fields (including cleaning_up).
fn assert_previous_cleanup_wire(id: &str, status: &str, ls: &str, page: &str, detail: &str) {
    #[derive(serde::Deserialize)]
    struct PreviousClient {
        jobs: Vec<PreviousClientJob>,
    }
    #[derive(serde::Deserialize)]
    struct PreviousClientJob {
        id: String,
        phase: wrq_runner::Phase,
        outcome: Option<wrq_runner::Outcome>,
    }
    #[derive(serde::Deserialize)]
    struct PreviousPageJob {
        id: String,
        state: String,
        live: bool,
    }
    for body in [status, ls] {
        let wire: PreviousClient = serde_json::from_str(body).unwrap();
        let [job] = wire.jobs.as_slice() else {
            panic!("expected one job: {body}");
        };
        assert_eq!(job.id, id);
        assert_eq!(job.phase, wrq_runner::Phase::Stopping);
        assert!(job.outcome.is_none());
    }
    let page: Vec<PreviousPageJob> = serde_json::from_str(page).unwrap();
    let [row] = page.as_slice() else {
        panic!("expected one page row");
    };
    let detail: PreviousPageJob = serde_json::from_str(detail).unwrap();
    for view in [row, &detail] {
        assert_eq!(view.id, id);
        assert_eq!(view.state, "stopping");
        assert!(view.live);
    }
}

#[test]
fn finished_wait_skips_large_log_unless_replay_is_requested() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let fixture = Fixture::with_env(Fixture::DEFAULT_HOST, "8", &[("WRQ_HTTP_ADDR", &address)]);
    let http = fixture.root().join("config-http");
    fs::create_dir_all(http.join("wrq")).unwrap();
    fs::write(
        http.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let line = "retained-".repeat(1_000);
    fixture.job(
        &format!("{}exit 137", format!("echo {line}; ").repeat(10)),
        "30s",
    );
    // The extra argument is ignored by the command but puts the full replay job over 64 KiB.
    // Exec permits the large input; run streams it and ensures the job has ended before wait.
    let run = fixture
        .cmd(&["run", "gate", "--", &"x".repeat(70_000)])
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(137),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let expected = format!("{line}\n").repeat(10);
    assert!(run.stdout == expected.as_bytes(), "run log did not match");
    let listing = fixture.cmd(&["ls", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    // Older clients can still fetch just the verdict with the pre-replay wait endpoint.
    let response = ureq::get(&format!("http://{address}/api/v1/client/wait?id={id}"))
        .timeout(Duration::from_secs(2))
        .call()
        .unwrap();
    let verdict: serde_json::Value = serde_json::from_reader(response.into_reader()).unwrap();
    assert_eq!(verdict["ended"], true);
    assert_eq!(verdict["exit_code"], 137);
    for config in [&http, &fixture.root().join("config-isolated")] {
        let start = Instant::now();
        let output = fixture
            .cmd(&["wait", id])
            .env("XDG_CONFIG_HOME", config)
            .env("WRQ_TIMING", "1")
            .output()
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(137), "{stderr}");
        assert!(
            output.stdout.is_empty(),
            "wait replayed {} bytes",
            output.stdout.len()
        );
        assert!(stderr.contains("failed (exit 137)"), "{stderr}");
        if config == &http {
            assert!(stderr.contains("GET /api/v1/client/replay"), "{stderr}");
            assert!(stderr.contains("calls=1 "), "{stderr}");
        }
        let replay = fixture
            .cmd(&["wait", id, "--replay"])
            .env("XDG_CONFIG_HOME", config)
            .output()
            .unwrap();
        assert_eq!(replay.status.code(), Some(137));
        assert!(replay.stdout == expected.as_bytes(), "replay did not match");
    }
}

#[test]
fn docker_wait_retention_keeps_container_exit_code() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let mut fixture = Fixture::new();
    fixture.job("echo retained; exit 23", "30s");
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(output.stdout, b"retained\n");
    let attempts = fixture.root().join("state/attempts");
    let path = attempts.join(&id).join("state.json");
    let saved = serde_json::to_vec(
        &wrq_runner::read_attempt_readonly(&attempts, &id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let config = fixture.root().join("host.toml");
    let prior = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{prior}\n[retention]\nattempts='0s'\n")).unwrap();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    fixture.spawn_server_with_address(true, &address);
    fixture.wait_ready();
    assert!(
        wrq_runner::attempt_version_readonly(&attempts, &id).is_none(),
        "startup sweep must actually remove the attempt"
    );
    let http = fixture.root().join("config-http");
    fs::create_dir_all(http.join("wrq")).unwrap();
    fs::write(
        http.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let replay = fixture
        .cmd(&["wait", &id, "--replay"])
        .env("XDG_CONFIG_HOME", http)
        .env("WRQ_TIMING", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&replay.stderr);
    assert_eq!(replay.status.code(), Some(23), "{stderr}");
    assert!(stderr.contains("logs expired"), "{stderr}");
    assert!(stderr.contains("GET /api/v1/client/replay"), "{stderr}");
    for state_still_exists in [false, true] {
        // Retention publishes the expiry marker before deleting the old attempt directory.
        if state_still_exists {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &saved).unwrap();
        }
        let output = fixture.cmd(&["wait", &id]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(23), "{stderr}");
        assert_eq!(output.stdout, b"");
        assert!(stderr.contains("logs expired"), "{stderr}");
    }
}

impl Fixture {
    /// Wait until the job's first output shows it runs.
    fn wait_running(&self, id: &str) {
        let started = Instant::now();
        loop {
            let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
            let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
            if jobs
                .iter()
                .find(|job| job["id"] == id)
                .and_then(|job| job.pointer("/attempt/last_output_ms"))
                .is_some_and(serde_json::Value::is_number)
            {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(120));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
    }
    /// The ids of the job containers on the Docker host, running or not.
    fn job_containers(&self) -> Vec<String> {
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        let listed = if let Some(fake) = &self.docker {
            fake.docker(&[
                "ps",
                "--all",
                "--quiet",
                "--filter",
                &host,
                "--filter",
                "label=wrq.job",
            ])
            .text()
        } else {
            let output = Command::new("timeout")
                .args(["600", "docker", "ps", "--all", "--quiet", "--filter", &host])
                .args(["--filter", "label=wrq.job"])
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        listed.split_whitespace().map(str::to_owned).collect()
    }
    /// A job's phase as `ls` shows it.
    fn phase(&self, id: &str) -> String {
        let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        jobs.iter().find(|job| job["id"] == id).unwrap()["phase"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    /// SIGTERM the service and wait for it to exit 0 inside the stop timeout.
    fn terminate(&mut self) {
        Self::signal(&self.server, "-TERM");
        let stopped = Instant::now();
        let status = loop {
            if let Some(status) = self.server.try_wait().unwrap() {
                break status;
            }
            assert!(
                stopped.elapsed() < Duration::from_secs(100),
                "the service did not exit within the stop timeout"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        };
        assert_eq!(status.code(), Some(0));
    }
}

const ONE_CPU: &str = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
const TWO_CPUS: &str = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
const THREE_CPUS: &str = "[cpus]\ntla=[]\ngeneral=[0,1,2]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";

/// `wrq reload` gives the jobs admitted afterwards the new host config and leaves the running job's
/// container alone; a bad file is refused with its line and the old config stays.
#[test]
fn docker_reload_applies_to_later_jobs_and_leaves_the_running_one_untouched() {
    let fixture = Fixture::with_host(ONE_CPU);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let first = fixture.submit();
    fixture.wait_running(&first);
    let second = fixture.submit();
    assert_eq!(fixture.phase(&second), "Queued", "one CPU runs one job");
    let containers = fixture.job_containers();
    assert_eq!(containers.len(), 1);

    fs::write(fixture.root().join("host.toml"), "[cpus\ntla=[]\n").unwrap();
    let refused = fixture.cmd(&["reload"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(64));
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("line 1"), "{message}");
    assert!(message.contains("the running config stays"), "{message}");
    assert_eq!(
        fixture.phase(&second),
        "Queued",
        "a bad file changes nothing"
    );

    fs::write(fixture.root().join("host.toml"), TWO_CPUS).unwrap();
    let reloaded = fixture.cmd(&["reload"]).output().unwrap();
    assert!(
        reloaded.status.success(),
        "{}",
        String::from_utf8_lossy(&reloaded.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&reloaded.stdout),
        "host config reloaded\n"
    );
    fixture.wait_running(&second);
    assert_eq!(fixture.phase(&first), "Running");
    let after = fixture.job_containers();
    assert!(
        containers.iter().all(|id| after.contains(id)),
        "the running job's container was replaced: {containers:?} then {after:?}"
    );
}

/// `wrq queue hold` starts nothing more, takes a job submitted meanwhile and leaves the running one
/// alone; the hold is still there after the service restarts, `status` says since when and why, and
/// `wrq queue release` starts the waiting job.
#[test]
fn docker_a_held_queue_survives_a_restart_and_a_release_starts_the_waiting_job() {
    let mut fixture = Fixture::with_host(TWO_CPUS);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let running = fixture.submit();
    fixture.wait_running(&running);

    let held = fixture
        .cmd(&["queue", "hold", "--reason", "deploying 3f2a9c1"])
        .output()
        .unwrap();
    assert!(
        held.status.success(),
        "{}",
        String::from_utf8_lossy(&held.stderr)
    );
    let said = String::from_utf8_lossy(&held.stdout).into_owned();
    assert!(said.contains("queue held since"), "{said}");
    assert!(said.contains("deploying 3f2a9c1"), "{said}");
    let waiting = fixture.submit();
    assert_eq!(
        fixture.phase(&waiting),
        "Queued",
        "a free CPU starts nothing"
    );

    fixture.restart();
    assert_eq!(
        fixture.phase(&running),
        "Running",
        "the running job goes on"
    );
    assert_eq!(
        fixture.phase(&waiting),
        "Queued",
        "the restart did not open the queue"
    );
    let status = fixture.cmd(&["status", "--all"]).output().unwrap();
    let note = String::from_utf8_lossy(&status.stderr).into_owned();
    assert!(note.contains("queue held since"), "{note}");
    assert!(note.contains("deploying 3f2a9c1"), "{note}");

    let released = fixture.cmd(&["queue", "release"]).output().unwrap();
    assert!(released.status.success());
    assert_eq!(
        String::from_utf8_lossy(&released.stdout),
        "queue released\n"
    );
    fixture.wait_running(&waiting);
    let status = fixture.cmd(&["status", "--all"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&status.stderr).contains("queue held"));
}

/// `wrq queue status` says whether the queue is held and what a restart waits for; with nothing
/// running a restart loses no job. (On the fake Docker: no job runs here.)
#[test]
fn queue_status_says_the_hold_and_that_nothing_is_running() {
    let fixture = Fixture::new();
    let said = |args: &[&str]| {
        let output = fixture.cmd(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(
        said(&["queue", "status"]),
        "queue not held\nnothing is running: a restart loses no job\n"
    );
    said(&["queue", "hold", "--reason", "deploying 3f2a9c1"]);
    let held = said(&["queue", "status"]);
    assert!(held.starts_with("queue held since"), "{held}");
    assert!(
        held.ends_with("deploying 3f2a9c1\nnothing is running: a restart loses no job\n"),
        "{held}"
    );
    said(&["queue", "release"]);
    assert!(said(&["queue", "status"]).starts_with("queue not held\n"));

    let mut request = Request::new("deploy-hold");
    request.reason = Some("deploying test".into());
    request.hold_limit_minutes = Some(30);
    let mut child = fixture
        .cmd(&["vm", "deploy-hold"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &request).unwrap();
    let output = child.wait_with_output().unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["code"], 0, "{reply}");
    assert!(said(&["queue", "status"]).contains("deploy hold limit: 30m;"));
    said(&["queue", "release"]);
}

impl Fixture {
    /// Put this build in the volume as `version`, where `versions/<version>/wrq` is, with the
    /// manifest its `version --check` supports.
    fn place_version(&self, version: &str) -> PathBuf {
        let binary = self.root().join("state/versions").join(version).join("wrq");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        let staged = binary.with_file_name("wrq.new");
        if fs::hard_link(env!("CARGO_BIN_EXE_wrq"), &staged).is_err() {
            fs::copy(env!("CARGO_BIN_EXE_wrq"), &staged).unwrap();
            fs::File::open(&staged).unwrap().sync_all().unwrap();
        }
        fs::rename(&staged, &binary).unwrap();
        // Renaming two hard links to the same inode is a no-op.
        if staged.exists() {
            fs::remove_file(&staged).unwrap();
        }
        let said = Command::new(&binary)
            .args(["version", "--check"])
            .output()
            .unwrap();
        let facts: wrq_coordinator::Facts = serde_json::from_slice(&said.stdout).unwrap();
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
        wrq_coordinator::proxy(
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
    let fixture = Fixture::with_env(Fixture::DEFAULT_HOST, "2", &[("WRQ_VERSION", "998.0.0")]);
    let root = fixture.root().join("state");
    let predecessor = fixture.place_version("998.0.0");
    fs::remove_file(&predecessor).unwrap();
    fs::write(&predecessor, "#!/bin/sh\nprintf '{\"pid\":%s,\"token\":\"%s\",\"version\":\"998.0.0\",\"step\":\"service up\",\"since_ms\":1}' \"$$\" \"$WRQ_STARTUP_TOKEN\" > \"$WRQ_ROOT/startup.json\"\necho predecessor\nsleep 0.1\n").unwrap();
    fs::set_permissions(&predecessor, fs::Permissions::from_mode(0o755)).unwrap();
    let candidate = fixture.place_version("999.0.0");
    let protocol = wrq_core::PROTOCOL_VERSION;
    let schema = wrq_coordinator::LEDGER_SCHEMA + 1;
    fs::write(
        candidate.with_file_name("manifest.toml"),
        format!("version='999.0.0'\nprotocol={protocol}\nledger_schema={schema}\n"),
    )
    .unwrap();
    fs::remove_file(&candidate).unwrap();
    fs::write(&candidate, format!("#!/bin/sh\nif [ \"$1\" = version ]; then echo '{{\"protocol\":{protocol},\"ledger_schema\":{schema},\"handover\":true}}'; else touch \"$WRQ_ROOT/migration-started\"; fi\n")).unwrap();
    fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("backup-pre-schema-1"), "operator file").unwrap();
    let boot = fixture
        .cmd(&["serve", "--config", "not-read-by-fixture"])
        .output()
        .unwrap();
    assert!(boot.status.success(), "{boot:?}");
    assert_eq!(boot.stdout, b"predecessor\n");
    // Call the real reload handler on the same state directory after the launcher refusal.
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
    let schema = wrq_coordinator::LEDGER_SCHEMA + 1;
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
    fn request_during_switch(&mut self, request: &Request) -> (PathBuf, wrq_coordinator::Response) {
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

/// A newer version in the volume replaces the running service in the same process: `wrq reload`
/// says so, the pid stays, the file it runs changes, and no request made meanwhile fails.
#[test]
fn reload_switches_to_a_newer_version_in_place_and_no_request_fails() {
    let mut fixture = Fixture::start(
        Fixture::DEFAULT_HOST,
        "8",
        &[
            ("WRQ_STARTUP_TOKEN", "fixture"),
            ("WRQ_HANDOVER_SUPPORTED", "1"),
        ],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let (pid, before) = (fixture.server.id(), fixture.running_binary());
    let (binary, reply) = fixture.request_during_switch(&Request::new("ls"));
    assert_eq!((reply.code, reply.error), (0, None));
    let call = |args: &[&str]| {
        let reply = fixture.cmd(args).output().unwrap();
        assert!(
            reply.status.success(),
            "{args:?}: {reply:?}\n{}",
            fixture.log()
        );
        String::from_utf8(reply.stdout).unwrap()
    };

    // The service writes the startup line before it starts answering, so this reply also
    // orders the log assertion. Now issue a fresh CLI request to the new version.
    let log = fixture.log();
    assert!(log.contains("wrq: switching to version 999.0.0"), "{log}");
    assert!(log.contains("wrq: running version 999.0.0"), "{log}");
    assert_eq!(fixture.server.id(), pid);
    assert_ne!(binary, before);
    assert_eq!(fixture.running_binary(), binary);
    call(&["ls", "--all", "--json"]);
    let root = fixture.root().join("state");
    let handover = wrq_coordinator::Handover::read(&root)
        .unwrap()
        .pop()
        .unwrap();
    let startup = wrq_coordinator::Startup::read(&root).unwrap();
    assert_eq!(startup.handover_id.as_deref(), Some(handover.id.as_str()));
    assert_eq!(startup.pid, pid);
    assert_eq!(call(&["reload"]), "host config reloaded\n");
    let _ = fixture.remaining("finishing reload scenario");
}

/// The switch keeps a running container job and a running TLA job: their containers are the same
/// before and after, the new version goes on observing them, and a job submitted while it happens
/// is queued, not lost.
#[test]
fn docker_switch_keeps_running_jobs_and_loses_no_submission() {
    let rev = include_str!("../../../just/deps/tlx.rev").trim();
    let config = format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='300s'\n[tla]\ntlx_rev='{rev}'");
    let mut fixture = Fixture::start(
        &config,
        "8",
        &[],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let engines = fixture.docker.as_ref().unwrap().tla_image(None);
    let tlx = engines.join("tlx");
    let script = fs::read_to_string(&tlx).unwrap();
    assert!(script.contains("sleep 1\n"));
    fs::write(&tlx, script.replace("sleep 1\n", "sleep 0.05\n")).unwrap();
    fs::create_dir(fixture.root().join("model")).unwrap();
    fs::write(
        fixture.root().join("model/Long.tla"),
        "---- MODULE Long ----\nEXTENDS Naturals, FiniteSets\nVARIABLE x\nInit == x = 0\n\\* Each state costs real work, so the unbounded model fills its memory limit slowly.\nCost == Cardinality({i \\in 1..20000 : (i + x) % 7 = 0})\nNext == /\\ Cost > 0 /\\ x' = x + 1\n====\n",
    )
    .unwrap();
    fs::write(
        fixture.root().join("model/long.cfg"),
        "INIT Init\nNEXT Next\n",
    )
    .unwrap();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let mut jobs = fs::read_to_string(fixture.root().join(".wrq.toml")).unwrap();
    jobs.push_str("[jobs.model]\nkind='tla'\nmodel_dir='model'\nspec='Long'\ncfgs=['long.cfg']\n");
    fs::write(fixture.root().join(".wrq.toml"), jobs).unwrap();

    let container_job = fixture.submit();
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tla_job = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    fixture.wait_running(&container_job);
    let generated = |fixture: &Fixture| -> u64 {
        let output = fixture.cmd(&["status", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        jobs.iter()
            .find(|job| job["id"] == tla_job)
            .and_then(|job| job.pointer("/attempt/level_series"))
            .and_then(serde_json::Value::as_array)
            .and_then(|series| series.last())
            .and_then(|level| level.pointer("/counts/generated"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    while generated(&fixture) == 0 {
        wrq_runner::clock::sleep_blocking(
            fixture
                .remaining("the TLA job never ran")
                .min(Duration::from_millis(20)),
        );
    }
    let containers = fixture.job_containers();
    assert!(
        containers.len() >= 2,
        "both jobs run: {containers:?}\n{}",
        fixture.log()
    );

    let queued_before = fixture.submit();
    let request = fixture.handoff_submission();
    let (binary, reply) = fixture.request_during_switch(&request);
    assert_eq!((reply.code, reply.error), (0, None));
    assert_eq!(fixture.running_binary(), binary);
    let queued_during = request.submission.unwrap().id;
    assert_eq!(reply.jobs[0].id, queued_during);
    let seen = generated(&fixture);
    let queued_after = fixture.submit();

    assert_eq!(fixture.phase(&container_job), "Running");
    assert_eq!(fixture.phase(&tla_job), "Running");
    let after = fixture.job_containers();
    assert!(
        containers.iter().all(|id| after.contains(id)),
        "a running job's container was replaced: {containers:?} then {after:?}"
    );
    for id in [&queued_before, &queued_during, &queued_after] {
        assert_eq!(
            fixture.phase(id),
            "Queued",
            "one CPU runs one container job"
        );
    }
    while generated(&fixture) <= seen {
        wrq_runner::clock::sleep_blocking(
            fixture
                .remaining("the new version does not observe the TLA job")
                .min(Duration::from_millis(20)),
        );
    }
}

/// SIGHUP does the same as `wrq reload`; a bad file is logged and the service goes on.
#[test]
fn docker_sighup_reloads_the_host_config() {
    let fixture = Fixture::with_host(ONE_CPU);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let first = fixture.submit();
    fixture.wait_running(&first);
    let second = fixture.submit();
    assert_eq!(fixture.phase(&second), "Queued");

    fs::write(fixture.root().join("host.toml"), "[cpus\n").unwrap();
    Fixture::signal(&fixture.server, "-HUP");
    let log = fixture.root().join("server.log");
    let started = Instant::now();
    while !fs::read_to_string(&log)
        .unwrap()
        .contains("host config reload failed")
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    assert_eq!(fixture.phase(&second), "Queued");

    fs::write(fixture.root().join("host.toml"), THREE_CPUS).unwrap();
    Fixture::signal(&fixture.server, "-HUP");
    fixture.wait_running(&second);
    assert_eq!(fixture.phase(&first), "Running");
}

/// SIGTERM of the built service while a job runs: it exits 0, the job's containers keep running as
/// siblings, and the next start adopts the job, which ends with its own outcome.
#[test]
fn docker_sigterm_exits_zero_and_the_running_job_survives_the_stop() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let running = fixture.job_containers();
    assert!(
        !running.is_empty(),
        "the job container was removed by the stop"
    );
    let mut inspect_args = vec!["inspect", "--format", "{{.State.Running}}"];
    inspect_args.extend(running.iter().map(String::as_str));
    let inspected = fixture.docker_ok(&inspect_args);
    assert!(
        inspected.contains("true"),
        "the job container stopped with the service"
    );
    fixture.start_server();
    fixture.wait_running(&id);
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        jobs.iter().find(|job| job["id"] == id).unwrap()["phase"],
        "Running"
    );
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    fixture.assert_resources(false);
}

/// A host stop takes the job's containers with the runner. After SIGTERM and the loss of the
/// containers, the next start ends the job `interrupted by a runner stop` with its logs kept.
#[test]
fn docker_a_job_whose_containers_are_gone_after_a_stop_ends_interrupted() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let containers = fixture.job_containers();
    assert_ne!(containers.len(), 0);
    let mut rm_args = vec!["rm", "--force"];
    rm_args.extend(containers.iter().map(String::as_str));
    fixture.docker_ok(&rm_args);
    fixture.start_server();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(70), "{stderr}");
    assert!(stderr.contains("interrupted by a runner stop"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("ready"));
    fixture.assert_resources(false);
}

#[test]
fn fixture_client_does_not_inherit_the_production_coordinator() {
    let fixture = Fixture::new();
    std::env::set_var("WRQ_URL", "https://production.invalid");
    let mut command = fixture.cmd(&["ls"]);
    let env: std::collections::HashMap<_, _> = command.get_envs().collect();
    assert_eq!(env.get(std::ffi::OsStr::new("WRQ_URL")), Some(&None));
    assert_eq!(env.get(std::ffi::OsStr::new("WRQ_CONTEXT")), Some(&None));
    assert_eq!(
        env.get(std::ffi::OsStr::new("XDG_CONFIG_HOME")),
        Some(&Some(fixture.root().join("config-isolated").as_os_str()))
    );
    assert!(command.output().unwrap().status.success());
    std::env::remove_var("WRQ_URL");
}

/// A host restart takes the runner and the job containers with it and leaves no stop marker (here:
/// the service is killed and its containers removed). The next start closes both running jobs, a
/// container job and a Quint check without a checkpoint, as `interrupted by a host restart`: exit
/// code 70, logs kept, and the CPUs they held go back to the queue.
#[test]
fn docker_jobs_running_at_a_host_restart_end_interrupted_and_the_queue_goes_on() {
    let rev = include_str!("../../../just/deps/tlx.rev").trim();
    let mut fixture = Fixture::with_host(&format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='384MiB'\ntime_cap='8s'\n[tla]\ntlx_rev='{rev}'"));
    let _ = fixture.docker.as_ref().unwrap().quint_image(None);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    fs::write(
        fixture.root().join("slow.qnt"),
        include_str!("../../wrq-runner/tests/fixtures/quint/slow.qnt"),
    )
    .unwrap();
    let jobs = fs::read_to_string(fixture.root().join(".wrq.toml")).unwrap();
    fs::write(
        fixture.root().join(".wrq.toml"),
        format!("{jobs}\n[jobs.slow]\nkind='quint'\nmodel='slow.qnt'\nmodule='slow'\ninit='init'\nstep='step'\ninvariants=['NonNegative']\n"),
    )
    .unwrap();
    let container = fixture.submit();
    let quint = {
        let output = fixture.cmd(&["submit", "slow"]).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    fixture.wait_running(&container);
    fixture.wait_running(&quint);
    // A job waiting behind the running container job (one general CPU) must still run afterwards.
    let queued = fixture.submit();
    // Killed, not stopped: no marker is written. Then the containers go before the next start.
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let containers = fixture.job_containers();
    assert!(
        containers.len() >= 2,
        "both jobs left containers: {containers:?}"
    );
    let mut rm_args = vec!["rm", "--force"];
    rm_args.extend(containers.iter().map(String::as_str));
    fixture.docker_ok(&rm_args);
    fixture.start_server();
    for id in [&container, &quint] {
        let output = fixture.cmd(&["wait", id]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(70), "{id}: {stderr}");
        assert!(stderr.contains("interrupted by a host restart"), "{stderr}");
    }
    let output = fixture
        .cmd(&["wait", &container, "--replay"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("ready"));
    // The queued container job took the freed CPU and runs.
    fixture.wait_running(&queued);
    assert!(fixture
        .cmd(&["cancel", &queued])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture.cmd(&["wait", &queued]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    fixture.assert_resources(false);
}

/// The runner alone restarts (a stop, then a start) while a job runs: the start adopts the job's
/// containers by label, replaces none, and the job ends with its own outcome and the output it
/// wrote after the restart. The job waits for `/tmp/go`, which the test creates once the runner is
/// back, so it is still running at the restart however long that takes and ends the moment it is over.
#[test]
fn a_running_job_survives_a_runner_restart_and_ends_truthfully() {
    let mut fixture = Fixture::new();
    fixture.job(
        "echo ready; until test -e /tmp/go; do sleep 0.1; done; echo finished; exit 3",
        "300s",
    );
    let id = fixture.submit();
    fixture.wait_running(&id);
    let before = fixture.job_containers();
    assert_ne!(before.len(), 0);
    fixture.terminate();
    fixture.start_server();
    assert_eq!(
        fixture.job_containers(),
        before,
        "the start replaced a container"
    );
    assert_eq!(fixture.phase(&id), "Running");
    fixture.docker_ok(&["exec", &before[0], "touch", "/tmp/go"]);
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("failed (exit 3)"), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ready") && stdout.contains("finished"),
        "{stdout}"
    );
    fixture.assert_resources(false);
}

#[test]
fn recovery_publishes_exit_before_retention_finishes() {
    let mut fixture = Fixture::new();
    fixture.job(
        "echo ready; until test -e /tmp/go; do sleep 0.1; done; echo finished; exit 3",
        "300s",
    );
    let id = fixture.submit();
    fixture.wait_running(&id);
    let container = fixture.job_containers().pop().unwrap();
    fixture.terminate();
    let fake = fixture.docker.as_ref().unwrap();
    fake.docker(&["exec", &container, "touch", "/tmp/go"]);
    assert_eq!(fake.docker(&["wait", &container]).text().trim(), "3");

    // Hold the orphan network sweep after the attempt check, even if the client is delayed.
    // The hold file is removed on unwinding; the PID check also releases it if nextest kills us.
    let state = fixture.root().join("state");
    let hold = tempfile::Builder::new()
        .prefix("retention-hold-")
        .tempfile_in(&state)
        .unwrap();
    let hold_path = hold.path().to_path_buf();
    let entered_path = state.join("retention-entered");
    let server_log = fixture.root().join("server.log");
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, op| {
            if op == "list_networks"
                && fs::read_to_string(&server_log)
                    .unwrap_or_default()
                    .contains("teardown_end")
            {
                let _ = fs::write(&entered_path, "");
                while hold_path.exists() {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
                }
            }
            None
        });
    fixture.spawn_server();
    let start = Instant::now();
    let mut seen = None;
    while start.elapsed() < Duration::from_secs(3) {
        if state.join("retention-entered").exists() {
            let output = fixture
                .cmd(&["ls", "--json"])
                .env("WRQ_CALL_SECS", "1")
                .env("WRQ_RECONNECT_SECS", "0")
                .output()
                .unwrap();
            // Settlement can publish before the coordinator copies the checked count. Wait for
            // both in the same reply while the sweep is still held.
            if output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("1 of 1 checked")
            {
                let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
                let job = jobs.iter().find(|job| job["id"] == id).unwrap();
                if job["phase"] == "Ended" {
                    seen = job["ended_ms"].as_u64();
                    break;
                }
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    hold.close().unwrap();
    let ended = seen.unwrap_or_else(|| {
        panic!(
            "exit not published while retention was blocked: {}",
            fs::read_to_string(fixture.root().join("server.log")).unwrap()
        )
    });
    fixture.wait_ready();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stdout).contains("finished"));
    let listed = fixture.cmd(&["ls", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let job = jobs.iter().find(|job| job["id"] == id).unwrap();
    assert_eq!(job["ended_ms"].as_u64(), Some(ended));
    fixture.assert_resources(false);
}

/// While the start reconciles the running jobs with Docker (slowed here: every Docker call of the
/// service takes half a second), `wrq status` answers at once with the ledger's jobs and says
/// "recovering" on stderr, exit 0; once reconciled it says nothing of the kind.
#[test]
fn status_says_recovering_while_the_runner_reconciles() {
    let mut fixture = Fixture::new();
    // The fake's stop ends the job at once, as the `trap 'exit 0' TERM` a real Docker needs here
    // (a shell that is process 1 ignores SIGTERM).
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let slow = fixture.root().join("state/slow-docker");
    fs::write(&slow, "").unwrap();
    let slow_hook = slow.clone();
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, _op| {
            if slow_hook.exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(500));
            }
            None
        });
    let started = Instant::now();
    fixture.spawn_server();
    let recovering = loop {
        let output = fixture.cmd(&["status", "--all"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success() && stderr.contains("recovering") {
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(&id),
                "the ledger's jobs are listed while recovering"
            );
            break stderr;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "no recovering answer: {stderr}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    };
    assert!(recovering.contains("1 running job"), "{recovering}");
    assert!(recovering.contains("0 of 1 checked"), "{recovering}");
    fs::remove_file(&slow).unwrap();
    fixture.wait_ready();
    loop {
        let output = fixture.cmd(&["status", "--all"]).output().unwrap();
        assert!(output.status.success());
        if !String::from_utf8_lossy(&output.stderr).contains("recovering") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    }
    assert_eq!(fixture.phase(&id), "Running");
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
}

/// A client that calls while the service starts retries for the wait it states
/// (`WRQ_RECONNECT_SECS`) and gets its answer; exit 69 comes only after that wait, and the message
/// names it.
#[test]
fn a_client_retries_during_the_start_before_exit_69() {
    let mut fixture = Fixture::new();
    fixture.terminate();
    let client = fixture
        .cmd(&["status", "--all"])
        .env("WRQ_RECONNECT_SECS", "60")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wrq_runner::clock::sleep_blocking(Duration::from_secs(1));
    fixture.spawn_server();
    let output = client.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.terminate();
    let started = Instant::now();
    let output = fixture
        .cmd(&["status", "--all"])
        .env("WRQ_RECONNECT_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(69));
    assert!(started.elapsed() >= Duration::from_secs(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("after waiting 1 s"), "{stderr}");
    // The fixture stops a running service when it is dropped.
    fixture.start_server();
}

/// A version whose manifest cannot serve the current clients is refused by `wrq reload` with the
/// reason: the service keeps its process and binary and goes on answering.
#[test]
fn reload_refuses_a_version_that_fails_the_check_and_changes_nothing() {
    let fixture = Fixture::new();
    let before = fixture.running_binary();
    let binary = fixture.place_version("999.0.0");
    fs::write(
        binary.with_file_name("manifest.toml"),
        "version = '999.0.0'\nprotocol = 99\nledger_schema = 1\n",
    )
    .unwrap();
    let refused = fixture.cmd(&["reload"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(64));
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("version 999.0.0 is refused"), "{message}");
    assert!(message.contains("protocol 99"), "{message}");
    assert_eq!(fixture.running_binary(), before);
    fixture.wait_ready();
    assert!(!fixture.log().contains("switching to version"));
}

#[test]
fn wait_binary_tolerates_a_missing_exe_during_exec() {
    // Linux can briefly have no /proc/<pid>/exe while the process execs a version.
    let expected = Path::new("/version/wrq");
    let mut calls = 0;
    Fixture::wait_binary(expected, || {
        calls += 1;
        if calls == 1 {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        } else {
            Ok(expected.to_path_buf())
        }
    });
    assert_eq!(calls, 2);
}

#[test]
fn bounded_fixture_client_stops_when_the_proxy_gets_no_reply() {
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::start(
        Fixture::DEFAULT_HOST,
        "8",
        &[],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let root = fixture.root().join("no-reply");
    fs::create_dir(&root).unwrap();
    let listener = UnixListener::bind(root.join("coordinator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = fixture
        .cmd(&["ls", "--all", "--json"])
        .env("WRQ_ROOT", root)
        .env("WRQ_CALL_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let peer_deadline = Instant::now() + Duration::from_secs(3);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < peer_deadline, "proxy never connected");
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            Err(error) => panic!("accepting proxy: {error}"),
        }
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut verb = String::new();
    BufReader::new(&socket).read_line(&mut verb).unwrap();
    assert_eq!(verb, "ls\n");

    // The peer never sends a reply; close it only when the client returns or the fail-safe fires.
    let output = std::thread::scope(|scope| {
        let (finished, wait) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            let _finished_or_timed_out =
                wait.recv_timeout(peer_deadline.saturating_duration_since(Instant::now()));
            drop(socket);
        });
        let output = client.wait_with_output().unwrap();
        drop(finished);
        output
    });
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(69), "{stderr}");
    assert_eq!(stderr, "wrq: Docker exec did not answer within 1 s\n");
}

/// A version blocked during recovery is given up with that step named.
/// The previous version runs again in the same process, and the failed version is not retried.
#[test]
fn a_version_that_never_becomes_ready_is_rolled_back_and_not_tried_again() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[("WRQ_READY_SECS", "1")],
        Some(wrq_runner::MockSocketServer::start()),
        Some(deadline),
    );
    let (pid, before) = (fixture.server.id(), fixture.running_binary());
    let binary = fixture.place_version("999.0.0");
    // Block the switched version's engine calls until the failed marker is written.
    // Recovery needs the engine even on an empty ledger, to look for orphaned resources.
    let marker = binary.with_file_name("failed");
    let block_file = fixture.root().join("state/block-switch-recovery");
    fs::write(&block_file, "").unwrap();
    let marker_hook = marker.clone();
    let block_hook = block_file.clone();
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, _op| {
            if block_hook.exists() {
                while !marker_hook.exists() {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
                }
            }
            None
        });
    let reload = || {
        let output = fixture.cmd(&["reload"]).output().unwrap();
        assert!(output.status.success(), "{output:?}\n{}", fixture.log());
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        reload(),
        "host config reloaded; switching to version 999.0.0\n"
    );

    // The failed marker is written before exec back. Wait for the original executable and
    // its second startup, not just the marker or a reply from the version being given up.
    let exe = format!("/proc/{pid}/exe");
    let log = loop {
        let running = fs::read_link(&exe);
        let log = fixture.log();
        if running.as_ref().is_ok_and(|path| path == &before)
            && log.matches("wrq: running version").count() >= 3
        {
            // The watchdog writes the reason before exec; earlier reads can see an empty file.
            let why = fs::read_to_string(&marker).unwrap_or_else(|error| {
                panic!(
                    "reading {} after rollback: {error}\n{log}",
                    marker.display()
                )
            });
            assert!(why.contains("did not become ready in 1s"), "{why}\n{log}");
            assert!(why.contains("last startup step: reconcile"), "{why}\n{log}");
            break log;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "rollback to {before:?} not observed at PID {pid}: executable={running:?}, failed marker={:?}\n{log}",
            fs::read_to_string(&marker)
        );
        wrq_runner::clock::sleep_blocking(left.min(Duration::from_millis(20)));
    };
    assert_eq!(log.matches("wrq: running version").count(), 3, "{log}");
    fixture.wait_ready();
    assert_eq!(reload(), "host config reloaded\n");
}

#[test]
fn startup_is_ready_before_recording_a_slow_large_image_inventory() {
    let fake = wrq_runner::MockSocketServer::start();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/slow-inventory.sh");
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[("WRQ_TEST_SLOW_INVENTORY", script.to_str().unwrap())],
        Some(fake),
        Some(Instant::now() + Duration::from_secs(6)),
    );
    let root = fixture.root().join("state");
    let version = wrq_coordinator::running_version();
    let record = root.join(format!("versions/{version}.json"));
    Fixture::wait_for(&root.join("inventory-entered"));
    assert!(!record.exists());
    let error = wrq_runner::retention_records(&root, &[version])
        .err()
        .unwrap();
    assert!(error.to_string().contains("skipped=no-record"), "{error}");
    let version_text = || {
        let output = fixture.cmd(&["version", "--runner"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    loop {
        let text = version_text();
        assert!(text.contains("startup: service up, since "), "{text}");
        if text.contains("in progress (batch 1 of 30)") {
            break;
        }
        assert!(
            Instant::now() < fixture.scenario_deadline.unwrap(),
            "{text}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }

    let next = fixture.place_version("999.0.0");
    assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
    assert!(version_text().contains("in progress"));
    assert_ne!(fixture.running_binary(), next);
    fs::write(root.join("inventory-release"), "").unwrap();
    fixture.wait_running_binary(&next);
    // This process runs outside a launcher container, so its record cannot be published.
    assert!(!record.exists());
    let calls = fs::read_to_string(root.join("inventory-calls")).unwrap();
    let sizes: Vec<usize> = calls.lines().map(|line| line.parse().unwrap()).collect();
    assert_eq!(sizes, vec![100; 30]);
    let log = loop {
        let log = fs::read_to_string(root.join("startup.log")).unwrap();
        if log.contains("record configured images after service up: failed after ") {
            break log;
        }
        assert!(Instant::now() < fixture.scenario_deadline.unwrap(), "{log}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert!(
        log.find("ledger open") < log.find("record configured images after service up"),
        "{log}"
    );
    for batch in 1..=30 {
        assert!(log.contains(&format!("batch {batch} of 30)")), "{log}");
    }
}

#[test]
fn startup_reports_only_the_first_id_of_a_twice_failed_batch() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/slow-inventory.sh");
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[
            ("WRQ_TEST_SLOW_INVENTORY", script.to_str().unwrap()),
            ("WRQ_TEST_INVENTORY_FAIL", "yes"),
        ],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(4)),
    );
    let root = fixture.root().join("state");
    fs::write(root.join("inventory-release"), "").unwrap();
    let first = format!("sha256:{:064}", 101);
    let second = format!("sha256:{:064}", 102);
    let log = loop {
        let log = fs::read_to_string(root.join("startup.log")).unwrap();
        if log.contains("failed after") {
            break log;
        }
        assert!(Instant::now() < fixture.scenario_deadline.unwrap(), "{log}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert!(
        log.contains(&format!("batch 2 of 30 (first ID {first})")),
        "{log}"
    );
    assert!(!log.contains(&second), "{log}");
    assert_eq!(
        fs::read_to_string(root.join("inventory-calls")).unwrap(),
        "100\n100\n100\n"
    );
    assert!(!root
        .join(format!(
            "versions/{}.json",
            wrq_coordinator::running_version()
        ))
        .exists());
}

#[test]
fn runner_version_shows_the_startup_step() {
    let fixture = Fixture::with_env(TWO_CPUS, "8", &[]);
    let version = fixture.cmd(&["version", "--runner"]).output().unwrap();
    assert!(version.status.success(), "{version:?}");
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.contains("startup: service up, since "), "{text}");
}

#[test]
fn rejected_second_start_preserves_the_lock_holders_startup_report() {
    let fixture = Fixture::with_env(TWO_CPUS, "8", &[]);
    let path = fixture.root().join("state/startup.json");
    let report = || {
        let mut report: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        report.as_object_mut().unwrap().remove("image_recording");
        report
    };
    let original = report();
    let version = || fixture.cmd(&["version", "--runner"]).output().unwrap();
    let before = version();
    assert!(before.status.success(), "{before:?}");
    assert!(String::from_utf8_lossy(&before.stdout).contains("startup: service up"));
    let rejected = fixture
        .cmd(&["serve", "--config", "host.toml"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(70), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("another coordinator owns this state directory"));
    assert_eq!(report(), original);
    let after = version();
    assert!(after.status.success(), "{after:?}");
    assert!(String::from_utf8_lossy(&after.stdout).contains("startup: service up"));
}

/// An older launcher without a selected-version identity cannot authorize build pruning.
#[test]
fn a_version_without_launcher_identity_does_not_prune_old_builds() {
    let fixture = Fixture::with_env(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "8",
        &[("WRQ_READY_SECS", "2"), ("WRQ_LAUNCHER_PROTOCOL", "5")],
    );
    for n in 1..=5 {
        fixture.place_version(&format!("0.1.0-{n}"));
    }
    let newest = fixture.root().join("state/versions/0.1.0-5/wrq");
    let reloaded = fixture.cmd(&["reload"]).output().unwrap();
    assert!(reloaded.status.success());
    fixture.wait_running_binary(&newest);
    let versions = fixture.root().join("state/versions");
    wrq_runner::clock::sleep_blocking(Duration::from_millis(2200));
    for n in 1..=5 {
        assert!(
            versions.join(format!("0.1.0-{n}")).exists(),
            "{}",
            fixture.log()
        );
    }
}

#[test]
fn handover_reload_save_failure_rolls_back_and_can_retry() {
    use wrq_coordinator::HANDOVER_PENDING;
    let fixture = Fixture::with_env(
        TWO_CPUS,
        "8",
        &[
            ("WRQ_STARTUP_TOKEN", "fixture"),
            ("WRQ_HANDOVER_SUPPORTED", "1"),
        ],
    );
    let predecessor = fixture.running_binary();
    let target = fixture.place_version("999.0.0");
    let db = rusqlite::Connection::open(fixture.root().join("state/state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_reload BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'reload fixture fault'); END;").unwrap();
    fs::write(
        fixture.root().join("host.toml"),
        TWO_CPUS.replace("2GiB", "4GiB"),
    )
    .unwrap();

    Fixture::signal(&fixture.server, "-HUP");
    let started = Instant::now();
    while !fixture.log().contains("host config reload failed") {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{}",
            fixture.log()
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert!(!target.with_file_name(HANDOVER_PENDING).exists());
    assert_eq!(fixture.running_binary(), predecessor);

    let reload = || fixture.cmd(&["reload"]).output().unwrap();
    let refused = reload();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("reload fixture fault"),
        "{refused:?}"
    );
    assert!(!target.with_file_name(HANDOVER_PENDING).exists());
    fixture.wait_running_binary(&predecessor);

    db.execute_batch("DROP TRIGGER refuse_reload").unwrap();
    let retried = reload();
    assert!(retried.status.success(), "{retried:?}");
    fixture.wait_running_binary(&target);
}

#[test]
fn handover_exec_refuses_an_unpublishable_record_and_records_exec_failure() {
    for obstructed in [true, false] {
        let mut fixture = Fixture::with_env(
            Fixture::DEFAULT_HOST,
            "8",
            &[
                ("WRQ_STARTUP_TOKEN", "fixture"),
                ("WRQ_HANDOVER_SUPPORTED", "1"),
            ],
        );
        let root = fixture.root().join("state");
        let binary = fixture.place_version("999.0.0");
        let record = root.join("handover.json");
        if obstructed {
            fs::create_dir(&record).unwrap();
        } else {
            // Pass the check, then leave no executable for the switch itself.
            fs::remove_file(&binary).unwrap();
            fs::write(
                &binary,
                format!(
                    "#!/bin/sh\nrm -- \"$0\"\nprintf '%s\\n' '{}'\n",
                    wrq_coordinator::check_line()
                ),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
        assert!(!fixture.server.wait().unwrap().success());
        if obstructed {
            assert!(fixture.log().contains("cannot publish handover.json"));
            assert!(binary.is_file());
            let fallback = fixture.place_version("1.0.0");
            fs::remove_file(&fallback).unwrap();
            fs::write(&fallback, r#"#!/bin/sh
printf '{"pid":%s,"token":"%s","version":"1.0.0","step":"service up","since_ms":1}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/fallback.tmp"
mv "$WRQ_ROOT/fallback.tmp" "$WRQ_ROOT/startup.json"
exit 37
"#).unwrap();
            fs::set_permissions(&fallback, fs::Permissions::from_mode(0o755)).unwrap();
            // Simulate the unit restarting the launcher after the predecessor exits.
            let output = fixture
                .cmd(&["serve", "--config", "missing-config"])
                .env_remove("WRQ_LAUNCHER_CHILD")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(37), "{log}");
            assert!(!log.contains("starting version 999.0.0"), "{log}");
        } else {
            let record = wrq_coordinator::Handover::read(&root)
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(record.target, "999.0.0");
            assert!(record
                .exec_failed
                .unwrap()
                .contains("cannot start version 999.0.0"));
            assert!(binary.with_file_name("failed").is_file());
        }
        fixture.start_server(); // Fixture teardown expects a running service.
    }
}

/// A refused version and one that never becomes ready both leave a running container job alone:
/// the same container, still running, after each.
#[test]
fn docker_refused_and_rolled_back_versions_keep_the_running_job() {
    let fixture = Fixture::with_env(
        &format!("{TWO_CPUS}\n[disk]\nmin_free='1MiB'\nmin_free_percent=0"),
        "8",
        &[("WRQ_READY_SECS", "0")],
    );
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    let containers = fixture.job_containers();
    let before = fixture.running_binary();

    let refused = fixture.place_version("998.0.0");
    fs::write(
        refused.with_file_name("manifest.toml"),
        "version = '998.0.0'\nprotocol = 99\nledger_schema = 1\n",
    )
    .unwrap();
    assert_eq!(
        fixture.cmd(&["reload"]).output().unwrap().status.code(),
        Some(64)
    );
    assert_eq!(fixture.running_binary(), before);
    assert_eq!(fixture.phase(&id), "Running");
    fs::remove_dir_all(refused.parent().unwrap()).unwrap();

    let unready = fixture.place_version("999.0.0");
    fs::write(fixture.root().join("state/block-switch-recovery"), "").unwrap();
    assert!(fixture.cmd(&["reload"]).output().unwrap().status.success());
    Fixture::wait_for(&unready.with_file_name("failed"));
    fixture.wait_running_binary(&before);
    assert_eq!(fixture.phase(&id), "Running");
    assert_eq!(fixture.job_containers(), containers);
}

#[path = "support/local_image_build.rs"]
mod local_image_build;
