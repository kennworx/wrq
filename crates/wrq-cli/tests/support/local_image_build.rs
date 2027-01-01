use super::*;

fn build(fixture: &Fixture, failure: bool) {
    let root = fixture.root();
    fixture.job("echo ran", "1s");
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    build: .\n",
    )
    .unwrap();
    fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let shim = root.join("bin/docker");
    let original = fs::read_to_string(&shim).unwrap();
    let ending = if failure { "exit 1" } else { ":" };
    fs::write(shim, format!("#!/bin/sh\nif [ \"$1\" = build ]; then\n  echo build >> '{0}/state/builds'\n  echo starting-image\n  while [ ! -e '{0}/state/release' ] && kill -0 \"$PPID\" 2>/dev/null; do sleep .02; done\n  [ -e '{0}/state/release' ] || exit 1\n  i=1; while [ \"$i\" -le 60 ]; do echo line-$i; i=$((i+1)); done\n  {ending}\nfi\n{original}", root.display())).unwrap();
}

fn queued(fixture: &Fixture, id: &str) {
    wait_for_queued_reason(fixture, id, "building image (");
}

fn wait_for_queued_reason(fixture: &Fixture, id: &str, reason: &str) {
    let start = Instant::now();
    loop {
        let output = fixture.cmd(&["status", id]).output().unwrap();
        let status = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(status.contains("Queued"), "{status}");
        if status.contains(reason) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(4), "{status}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
}

fn http_fixture() -> (Fixture, PathBuf) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    drop(listener);
    let fixture = Fixture::with_env(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "8",
        &[("WRQ_HTTP_ADDR", &address)],
    );
    let config = fixture.root().join("http-config");
    fs::create_dir_all(config.join("wrq")).unwrap();
    fs::write(
        config.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    (fixture, config)
}

fn wait_on(fixture: &Fixture, id: &str, config: Option<&Path>) -> Command {
    let mut cmd = fixture.cmd(&["wait", id]);
    if let Some(config) = config {
        // The Fake Docker exec shim invokes WRQ_TEST_BIN; HTTP must not fall back to it.
        cmd.env("XDG_CONFIG_HOME", config)
            .env_remove("WRQ_TEST_BIN");
    }
    cmd
}

#[test]
fn local_image_build_wait_streams_before_admission_on_both_transports() {
    let (fixture, http) = http_fixture();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    let mut waits: Vec<_> = [None, Some(http.as_path())]
        .into_iter()
        .enumerate()
        .map(|(i, config)| {
            let path = root.join(format!("wait-{i}.log"));
            let stderr = root.join(format!("wait-{i}.stderr.log"));
            let child = wait_on(&fixture, &id, config)
                .env("WRQ_TIMING", "1")
                .stdout(fs::File::create(&path).unwrap())
                .stderr(fs::File::create(&stderr).unwrap())
                .spawn()
                .unwrap();
            (child, path, stderr)
        })
        .collect();
    let start = Instant::now();
    let live = loop {
        if waits
            .iter()
            .all(|(_, path, _)| fs::read(path).unwrap() == b"build: starting-image\n")
        {
            break true;
        }
        if start.elapsed() >= Duration::from_secs(3) {
            break false;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    };
    fs::write(root.join("state/release"), "").unwrap();
    for (child, _, _) in &mut waits {
        assert!(child.wait().unwrap().success());
    }
    let saved = build_log(&fixture, &id);
    let digest = &saved.lines[61].text;
    let expected = expected_build_log("starting-image") + &format!("build: {digest}\nran\n");
    for (_, path, stderr) in &waits {
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
        let text = fs::read_to_string(stderr).unwrap();
        let timing = text.lines().last().unwrap();
        assert!(!timing.contains(" jobs="), "{timing}");
        let (_, job_ms) = timing.split_once(" job_ms=").unwrap();
        job_ms.parse::<u64>().unwrap();
    }
    assert!(
        live,
        "both transports must show build output before release"
    );
}

fn expected_build_log(first: &str) -> String {
    use std::fmt::Write as _;
    let mut log = format!("build: {first}\n");
    for i in 1..=60 {
        writeln!(log, "build: line-{i}").unwrap();
    }
    log
}

#[test]
fn local_image_build_shares_failure_without_reservations() {
    let (fixture, http) = http_fixture();
    build(&fixture, true);
    let ids = [fixture.submit(), fixture.submit()];
    for id in &ids {
        queued(&fixture, id);
    }
    fixture.assert_resources(false);
    let root = fixture.root();
    assert_eq!(
        fs::read_to_string(root.join("state/builds")).unwrap(),
        "build\n"
    );
    fs::write(root.join("state/release"), "").unwrap();
    for id in &ids {
        let output = fixture.cmd(&["wait", id, "--replay"]).output().unwrap();
        assert_eq!(output.status.code(), Some(70));
        assert!(String::from_utf8_lossy(&output.stderr).contains("image build failed:"));
        let log = String::from_utf8_lossy(&output.stdout);
        assert_eq!(log, expected_build_log("starting-image"));
        let listed = fixture.cmd(&["ls"]).output().unwrap();
        assert!(listed.status.success(), "{listed:?}");
        let listed = String::from_utf8_lossy(&listed.stdout);
        for line in 41..=60 {
            assert!(listed.contains(&format!("line-{line}")), "{listed}");
        }
        let saved = build_log(&fixture, id);
        assert_eq!(saved.lines[0].text, "starting-image");
        assert_eq!(saved.lines[0].service, "build:");
        assert!(log.ends_with("line-60\n"), "{log}");
    }
    for (id, config) in ids.iter().zip([None, Some(http.as_path())]) {
        let modern = wait_on(&fixture, id, config)
            .arg("--replay")
            .output()
            .unwrap();
        assert_eq!(modern.status.code(), Some(70), "{modern:?}");
        assert_eq!(
            modern.stdout,
            expected_build_log("starting-image").as_bytes()
        );
        fs::remove_file(root.join(format!("state/attempts/image-builds/{id}.job-build.sqlite")))
            .unwrap();
        let legacy = wait_on(&fixture, id, config)
            .arg("--replay")
            .output()
            .unwrap();
        assert_eq!(legacy.status.code(), Some(70), "{legacy:?}");
        let expected = expected_build_log("starting-image");
        assert_eq!(
            String::from_utf8(legacy.stdout).unwrap(),
            expected[expected.find("build: line-11\n").unwrap()..]
        );
    }
}

fn generic_job(fixture: &Fixture, recipe: &str) {
    fixture.job("echo ran", "1s");
    fs::write(
        fixture.root().join("compose.yml"),
        "services:\n  job:\n    build: .\n",
    )
    .unwrap();
    fs::write(fixture.root().join("Dockerfile"), recipe).unwrap();
}

#[test]
fn local_image_build_missing_generic_base_never_reaches_docker_build() {
    let fixture = Fixture::new();
    generic_job(&fixture, "FROM wrq-job:current\n");
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    let fake = fixture.docker.as_ref().unwrap();
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    let message = "base image wrq-job:current is not in the image store";
    assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    assert!(String::from_utf8_lossy(&output.stdout).contains(message));
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.starts_with("build ") || call.starts_with("pull ")));
}

#[test]
fn local_image_build_restores_generic_alias_and_logs_the_lookup() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    let content = "localhost/wrq-job:fixture";
    let current = "localhost/wrq-job:current";
    fake.image(content, tempfile::tempdir().unwrap().path());
    let selected = "localhost/wrq-job:selected";
    assert_eq!(fake.docker(&["tag", content, selected]).code, 0);
    assert_eq!(fake.docker(&["tag", selected, current]).code, 0);
    generic_job(&fixture, "FROM localhost/wrq-job:current\n");
    let first = fixture.cmd(&["wait", &fixture.submit()]).output().unwrap();
    assert!(first.status.success(), "{first:?}");
    assert_eq!(fake.docker(&["image", "rm", current]).code, 0);
    fs::write(fixture.root().join("changed"), "new build context").unwrap();
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = String::from_utf8_lossy(&output.stdout);
    assert_eq!(log.matches("image store lookup").count(), 1, "{log}");
    assert!(
        log.contains("engine=")
            && log.contains(
                "ref=localhost/wrq-job:current resolved=localhost/wrq-job:current found=true"
            ),
        "{log}"
    );
    assert!(
        log.contains(&format!("re-tagged {current} from {selected}")),
        "{log}"
    );
    fixture.clean_build_images();
    assert_eq!(fake.docker(&["image", "rm", current]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", selected]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", content]).code, 0);
}

#[test]
fn local_image_build_checks_the_job_image_accepted_by_reload() {
    let fixture = Fixture::new();
    let path = fixture.root().join("host.toml");
    let config = fs::read_to_string(&path).unwrap();
    for image in [
        "localhost/job-first:current",
        "localhost/job-second:current",
        "docker.io/library/node:lts-trixie",
    ] {
        fs::write(&path, format!("{config}\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://127.0.0.1:1'\ntoken_file='unused'\nrepositories=[]\njob_image='{image}'\n")).unwrap();
        let reply = fixture.cmd(&["reload"]).output().unwrap();
        assert!(reply.status.success(), "{reply:?}");
        generic_job(&fixture, &format!("FROM {image}\n"));
        let output = fixture.cmd(&["wait", &fixture.submit()]).output().unwrap();
        if image.starts_with("docker.io/") {
            assert!(output.status.success(), "{output:?}");
            fixture.clean_build_images();
        } else {
            assert_eq!(output.status.code(), Some(70), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stderr)
                .contains(&format!("base image {image} is not in the image store")));
        }
    }
}

#[test]
fn local_image_build_survives_cancellation_and_does_not_spend_job_timeout() {
    let fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    assert!(fixture.cmd(&["cancel", &id]).status().unwrap().success());
    let next = fixture.submit();
    queued(&fixture, &next);
    // The build alone takes longer than the job's declared timeout.
    wrq_runner::clock::sleep_blocking(Duration::from_millis(1100));
    let root = fixture.root();
    fs::write(root.join("state/release"), "").unwrap();
    passed(&fixture, &next);
    passed(&fixture, &fixture.submit());
    assert_eq!(
        fs::read_to_string(root.join("state/builds")).unwrap(),
        "build\n"
    );
}

fn build_log(fixture: &Fixture, id: &str) -> build_feed::Feed {
    let path = fixture
        .root()
        .join(format!("state/attempts/image-builds/{id}.job-build.sqlite"));
    build_feed::read(&path)
}

#[test]
fn admitted_image_build_log_survives_restart() {
    let mut fixture = Fixture::new();
    build(&fixture, false);
    fs::write(fixture.root().join("state/release"), "").unwrap();
    let id = fixture.submit();
    // Attempt completion is the event: the image probe must publish the log before admission.
    passed(&fixture, &id);
    let saved = build_log(&fixture, &id);
    let lines = &saved.lines;
    assert!(lines.len() >= 61);
    for (index, line) in lines.iter().enumerate() {
        assert_eq!(line.sequence, index + 1);
        assert_eq!(line.service, "build:");
    }
    assert_eq!(lines[0].text, "starting-image");
    assert_eq!(lines[60].text, "line-60");
    assert_eq!(saved.cursors.len(), 1);
    fixture.restart();
    assert_eq!(build_log(&fixture, &id), saved);
}

#[test]
fn local_image_build_restarts_for_a_queued_job_after_service_restart() {
    let mut fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    fixture.restart();
    queued(&fixture, &id);
    let root = fixture.root();
    fs::write(root.join("state/release"), "").unwrap();
    passed(&fixture, &id);
    assert_eq!(
        fs::read_to_string(root.join("state/builds")).unwrap(),
        "build\nbuild\n"
    );
}

#[test]
fn local_image_build_keeps_cancelled_requesters_tree_until_copy_finishes() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = Fixture::new();
    build(&fixture, false);
    let root = fixture.root();
    fs::create_dir(root.join("context")).unwrap();
    fs::rename(root.join("Dockerfile"), root.join("context/Dockerfile")).unwrap();
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    build: ./context\n",
    )
    .unwrap();
    let copy = root.join("bin/cp");
    fs::write(&copy, format!("#!/bin/sh\nif [ \"$1\" = -a ]; then\n touch '{0}/state/copying'\n while [ ! -f '{0}/state/copy-release' ] && kill -0 \"$PPID\" 2>/dev/null; do sleep .02; done\nfi\nexec /bin/cp \"$@\"\n", root.display())).unwrap();
    fs::set_permissions(copy, fs::Permissions::from_mode(0o755)).unwrap();
    let first = fixture.submit();
    let started = Instant::now();
    while !root.join("state/copying").exists() {
        assert!(started.elapsed() < Duration::from_secs(4));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    fs::write(root.join("outside-context"), "different archive").unwrap();
    let second = fixture.submit();
    // The source copy holds the build reservation, but no build client has started.
    wait_for_queued_reason(
        &fixture,
        &second,
        "waiting for image preparation (build reserved)",
    );
    assert!(fixture.cmd(&["cancel", &first]).status().unwrap().success());
    fs::write(root.join("state/copy-release"), "").unwrap();
    fs::write(root.join("state/release"), "").unwrap();
    passed(&fixture, &second);
}

#[test]
fn local_image_build_revalidates_ready_after_publication_retry() {
    let fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    let dir = root.join("state/attempts/image-builds");
    let blocked = dir.join(format!("{id}.job-build.sqlite"));
    let backup = dir.join(format!("{id}.test-backup"));
    if blocked.exists() {
        fs::rename(&blocked, &backup).unwrap();
    }
    fs::create_dir(&blocked).unwrap();
    fs::write(root.join("state/release"), "").unwrap();
    let started = Instant::now();
    let fake = fixture.docker.as_ref().unwrap();
    let image = loop {
        let images = fake.docker(&[
            "image",
            "ls",
            "--quiet",
            "--filter",
            "label=wrq.image.runner",
        ]);
        if fs::read_to_string(root.join("server.log"))
            .unwrap()
            .contains("could not retain image build records")
            && !images.text().trim().is_empty()
        {
            break images.text().trim().to_owned();
        }
        assert!(started.elapsed() < Duration::from_secs(3));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert_eq!(fake.docker(&["image", "rm", &image]).code, 0);
    fs::remove_dir(&blocked).unwrap();
    if backup.exists() {
        fs::rename(backup, &blocked).unwrap();
    }
    passed(&fixture, &id);
    assert_eq!(
        fs::read_to_string(root.join("state/builds")).unwrap(),
        "build\nbuild\n"
    );
}

#[test]
fn local_image_build_retries_an_unreadable_build_log() {
    let fixture = Fixture::new();
    build(&fixture, true);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    let deadline = Instant::now() + Duration::from_secs(10);
    let dir = root.join("state/attempts/image-builds");
    let key_path = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.file_name().unwrap().len() == 64)
        .unwrap();
    // Building status does not acknowledge the writer. Wait for its complete first
    // record; the build cannot emit any more output until we write `release`.
    wait_for_build_log_event(&key_path, "\tstarting-image\n", deadline);
    let backup = key_path.with_extension("test-backup");
    fs::rename(&key_path, &backup).unwrap();
    fs::create_dir(&key_path).unwrap();
    wait_for_build_log_event(
        &root.join("server.log"),
        "could not read build records",
        deadline,
    );
    fs::remove_dir(&key_path).unwrap();
    fs::rename(backup, key_path).unwrap();
    fs::write(root.join("state/release"), "").unwrap();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    let saved = build_log(&fixture, &id);
    assert_eq!(saved.lines.first().unwrap().text, "starting-image");
    assert_eq!(saved.lines.last().unwrap().text, "line-60");
}

fn wait_for_build_log_event(path: &Path, event: &str, deadline: Instant) {
    loop {
        let log = fs::read_to_string(path).unwrap();
        if log.contains(event) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing {event:?} in {}: {log}",
            path.display()
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

#[test]
fn local_image_build_tail_fault_does_not_stop_service() {
    let fixture = Fixture::new();
    build(&fixture, true);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    fs::create_dir(root.join(format!("state/attempts/image-builds/{id}.job-tail.sqlite"))).unwrap();
    fs::write(root.join("state/release"), "").unwrap();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("image build failed:"));
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    let output = fixture.cmd(&["wait", &fixture.submit()]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn local_image_build_rechecks_a_project_name_claimed_during_build() {
    let fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    let fake = fixture.docker.as_ref().unwrap();
    let collision = format!("wrq-{}", &id[..8]);
    assert_eq!(fake.docker(&["volume", "create", &collision]).code, 0);
    fs::write(fixture.root().join("state/release"), "").unwrap();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(fake.docker(&["volume", "rm", &collision]).code, 0);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn local_image_build_project_claim_fault_settles_job() {
    let fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    fixture.docker.as_ref().unwrap().on_call(|_engine, op| {
        if op.starts_with("volume create ") {
            return Some(Err(std::io::Error::other("claim-refused")));
        }
        None
    });
    fs::write(root.join("state/release"), "").unwrap();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("claim-refused"));
}

#[test]
fn local_image_build_claim_does_not_block_the_queue() {
    let fixture = Fixture::new();
    build(&fixture, false);
    let id = fixture.submit();
    queued(&fixture, &id);
    let root = fixture.root();
    let project = format!("wrq-{}", &id[..8]);
    let hook_root = root.clone();
    let target_op = format!("volume create {project}");
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, op| {
            if op == target_op {
                let _ = fs::write(hook_root.join("state/claiming"), "");
                for _ in 0..20 {
                    if hook_root.join("state/claim-release").exists() {
                        break;
                    }
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
                }
                let _ = fs::write(hook_root.join("state/claim-returned"), "");
                let _ = fs::write(hook_root.join("state/claim-done"), "");
            }
            None
        });
    fs::write(root.join("state/release"), "").unwrap();
    let started = Instant::now();
    while !root.join("state/claiming").exists() {
        assert!(started.elapsed() < Duration::from_secs(4));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let status = fixture.cmd(&["status", &id]).output().unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("Queued"));
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    // Foreground run makes lease-bearing requests while the independent job is admitted.
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(fixture.cmd(&["cancel", &id]).status().unwrap().success());
    let still_blocked = !root.join("state/claim-returned").exists();
    fs::write(root.join("state/claim-release"), "").unwrap();
    assert!(
        still_blocked,
        "the queue only made progress after the claim returned"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !root.join("state/claim-done").exists() {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(130)
    );
}

fn passed(fixture: &Fixture, id: &str) {
    let output = fixture.cmd(&["wait", id, "--replay"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let root = fixture.root();
    assert!(output.stdout.ends_with(b"\nran\n") || output.stdout == b"ran\n");
    let directory = root.join("state/attempts/image-builds");
    let log = fs::read_dir(directory)
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().len() == 64)
        .unwrap();
    assert!(fs::read_to_string(log.path())
        .unwrap()
        .contains("line-60\n"));
}

impl Fixture {
    pub(super) fn clean_build_images(&self) {
        let Some(fake) = &self.docker else {
            return;
        };
        let list = fake.docker(&[
            "image",
            "ls",
            "--quiet",
            "--filter",
            "label=wrq.image.runner",
        ]);
        for image in list.text().lines() {
            assert!(fake.docker(&["image", "rm", image]).code == 0);
        }
    }
}
