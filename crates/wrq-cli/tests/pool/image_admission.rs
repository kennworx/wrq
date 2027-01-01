mod image_admission {
    use super::*;

    fn assert_pool_on_a(job: &Job) {
        assert!(job
            .host
            .as_deref()
            .is_some_and(|name| name.starts_with("a-")));
        assert!(job.cpu_ids.is_empty());
        assert_eq!(job.admitted.as_ref().unwrap().pool_size, Some(1));
    }

    fn build(fixture: &Fixture, fail: bool) {
        let root = fixture.root();
        fixture.job("sleep 300");
        let compose = root.join("compose.yml");
        let yaml = fs::read_to_string(&compose).unwrap();
        fs::write(&compose, yaml.replace("image: alpine:3.20", "build: .")).unwrap();
        fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
        let shim = root.join("bin/docker");
        let original = fs::read_to_string(&shim).unwrap();
        let finish = if fail {
            "i=1; while [ $i -le 60 ]; do echo line-$i; i=$((i+1)); done; exit 1"
        } else {
            ":"
        };
        replace_shim(&shim, &format!("#!/bin/sh\nif [ \"$1\" = build ]; then\n  printf '%s\\n' \"$WRQ_ROOT\" >> '{0}/bin/builds'\n  echo \"starting-${{WRQ_ROOT##*/}}\"\n  i=0; while [ ! -e '{0}/bin/release' ] && [ $i -lt 400 ]; do sleep .02; i=$((i+1)); done\n  [ -e '{0}/bin/release' ] || exit 1\n  {finish}\nfi\n{original}", root.display()));
    }

    fn waiting(fixture: &Fixture, id: &str, host: &str) {
        let start = Instant::now();
        loop {
            let job = fixture.status(id);
            assert_eq!(job.phase, wrq_runner::Phase::Queued, "{job:?}");
            assert!(job.cpu_ids.is_empty() && job.admitted.is_none());
            if job
                .progress
                .and_then(|p| p.waiting_for)
                .is_some_and(|r| r.starts_with("building image ("))
            {
                assert_eq!(job.host.as_deref().unwrap().split('-').next(), Some(host));
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "no image waiting reason"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }

    fn release(fixture: &Fixture, hosts: &[&str]) {
        let root = fixture.root();
        let builds = fs::read_to_string(root.join("bin/builds")).unwrap();
        let expected = hosts
            .iter()
            .map(|host| format!("{}\n", root.join(host).display()))
            .collect::<String>();
        assert_eq!(builds, expected);
        fs::write(root.join("bin/release"), "").unwrap();
    }

    #[test]
    fn pool_image_build_waits_without_admission_and_shares_failure() {
        let fixture = Fixture::start(None, true);
        build(&fixture, true);
        let ids = [fixture.submit(), fixture.submit()];
        for id in &ids {
            waiting(&fixture, id, "a");
        }
        release(&fixture, &["a"]);
        for id in &ids {
            let output = fixture.command(&["wait", id, "--replay"]).output().unwrap();
            assert_eq!(output.status.code(), Some(70));
            assert!(String::from_utf8_lossy(&output.stderr).contains("image build failed:"));
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(log.starts_with("build: starting-a\n"), "{log}");
            assert!(log.ends_with("build: line-60\n"), "{log}");
            assert_eq!(log.lines().count(), 61, "{log}");
        }
    }

    #[test]
    fn pool_image_build_survives_cancellation_and_coordinator_restart() {
        let mut fixture = Fixture::start(None, true);
        build(&fixture, false);
        let cancelled = fixture.submit();
        waiting(&fixture, &cancelled, "a");
        let output = fixture.command(&["cancel", &cancelled]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id = fixture.submit();
        waiting(&fixture, &id, "a");
        let mut coordinator = fixture.children.pop().unwrap();
        coordinator.kill().unwrap();
        coordinator.wait().unwrap();
        fs::remove_file(fixture.root().join("coordinator/coordinator.sock")).unwrap();
        fs::remove_file(fixture.root().join("b/offline")).unwrap();
        shim_exec(
            &fixture,
            "[ \"$context:$*\" = 'a:vm runner-info' ] && sleep .5",
        );
        fixture.start_coordinator();
        waiting(&fixture, &id, "a");
        // Cross the silence threshold, but not the next five-second inventory poll.
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2200));
        waiting(&fixture, &id, "a");
        release(&fixture, &["a"]);
        let job = fixture.running(&id);
        assert_eq!(job.phase, wrq_runner::Phase::Running);
        assert_pool_on_a(&job);
        assert_eq!(
            fs::read_to_string(fixture.root().join("bin/builds"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    fn shim_exec(fixture: &Fixture, command: &str) {
        let path = fixture.root().join("bin/docker");
        let script = fs::read_to_string(&path).unwrap();
        replace_shim(
            &path,
            &script.replace("shift 6\n", &format!("shift 6\n{command}\n")),
        );
    }

    fn replace_shim(path: &Path, script: &str) {
        let staged = path.with_extension("new");
        fs::write(&staged, script).unwrap();
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(staged, path).unwrap();
    }

    #[test]
    fn pool_cpuset_exec_defers_while_compose_create_is_in_flight() {
        let fixture = Fixture::new();
        let root = fixture.root();
        let shim = root.join("bin/docker");
        let original = fs::read_to_string(&shim).unwrap();
        replace_shim(&shim, &format!("#!/bin/sh\ncase \"$*\" in\n  compose*' create '*) touch '{0}/bin/creating'; for i in $(seq 1 150); do [ ! -e '{0}/bin/release' ] || break; sleep .02; done; [ -e '{0}/bin/release' ] || exit 1;;\nesac\n{original}", root.display()));
        fixture.job("sleep 300");
        let id = fixture.submit();
        Fixture::socket(&root.join("bin/creating"));
        let host = fixture.status(&id).host.unwrap();
        let name = host.split_once('-').unwrap().0;
        let instance = fs::read_to_string(root.join(name).join("attempts/runner-id")).unwrap();
        let request = serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,
            "verb":"runner-move-cpuset", "id":id, "after":0, "expected_host":host,
            "placement_move":{"instance":instance.trim(), "generation":1, "cpus":[9]}});
        let other = if name == "a" { "b" } else { "a" };
        assert!(fixture.runner(other, &request)["error"]
            .as_str()
            .unwrap()
            .contains("host mismatch"));
        let busy = fixture.runner(name, &request);
        fs::write(root.join("bin/release"), "").unwrap();
        assert!(
            busy["error"]
                .as_str()
                .is_some_and(|error| error.contains("attempt lock busy")),
            "{busy}"
        );
        fixture.running(&id);
        // The runner's background poll can still hold the attempt lock after start.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let reply = fixture.runner(name, &request);
            if reply["error"].is_null() {
                break;
            }
            assert_eq!(reply["error"], "runner attempt lock busy or poisoned: try_lock failed because the operation would block; retry");
            assert!(Instant::now() < deadline, "{reply}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        assert!(fixture
            .fake
            .calls()
            .iter()
            .any(|call| call.starts_with("update --cpuset-cpus 9 ")));
    }

    #[test]
    fn pool_image_build_waiter_is_placed_again_if_host_goes_silent() {
        // The real pool service checks contact every five seconds; allow seven for placement.
        let fixture = Fixture::start(Some(20), true);
        build(&fixture, true);
        let id = fixture.submit();
        waiting(&fixture, &id, "a");
        let root = fixture.root();
        let log_path = root.join(format!(
            "coordinator/attempts/image-builds/{id}.job-build.sqlite"
        ));
        let publication = Instant::now();
        let a = loop {
            if log_path.is_file() {
                let saved = build_feed::read(&log_path);
                if saved
                    .lines
                    .first()
                    .is_some_and(|line| line.text == "starting-a")
                {
                    break saved;
                }
            }
            assert!(publication.elapsed() < Duration::from_secs(2));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        };
        assert_eq!(a.lines[0].text, "starting-a");
        fs::remove_file(root.join("b/offline")).unwrap();
        shim_exec(&fixture, "[ \"$context\" = a ] && context=b");
        let start = Instant::now();
        loop {
            if fs::read_to_string(root.join("bin/builds"))
                .unwrap()
                .lines()
                .count()
                == 2
            {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(7));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
        waiting(&fixture, &id, "b");
        release(&fixture, &["a", "b"]);
        let output = fixture
            .command(&["wait", &id, "--replay"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(70));
        assert!(output.stdout.ends_with(b"line-60\n"));
        let b = build_feed::read(&log_path);
        let lines = &b.lines;
        assert_eq!(lines.len(), 62);
        assert_eq!(lines[0], a.lines[0]);
        assert_eq!(lines[1].text, "starting-b");
        assert_eq!(lines[61].text, "line-60");
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(line.sequence, index + 1);
        }
        for (generation, cursor) in &a.cursors {
            assert_eq!(&b.cursors[generation], cursor);
        }
        assert_eq!(b.cursors.len(), 2);
    }

    fn admit_plain(fixture: &Fixture) -> String {
        let compose = fixture.root().join("compose.yml");
        let original = fs::read_to_string(&compose).unwrap();
        fs::write(&compose, original.replace("build: .", "image: alpine:3.20")).unwrap();
        let id = fixture.submit();
        fs::write(compose, original).unwrap();
        id
    }

    #[test]
    fn pool_image_build_rechecks_when_capacity_returns() {
        let fixture = Fixture::start(None, true);
        build(&fixture, false);
        let id = fixture.submit();
        waiting(&fixture, &id, "a");
        let holder = admit_plain(&fixture);
        assert_pool_on_a(&fixture.running(&holder));
        release(&fixture, &["a"]);
        let start = Instant::now();
        let image = loop {
            let output = fixture.fake.docker(&[
                "image",
                "ls",
                "--quiet",
                "--filter",
                "label=wrq.image.runner",
            ]);
            if let Some(image) = output.text().lines().next().filter(|_| {
                fixture
                    .status(&id)
                    .progress
                    .unwrap()
                    .waiting_for
                    .is_none_or(|reason| !reason.starts_with("building image ("))
            }) {
                break image.to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        };
        assert_eq!(fixture.fake.docker(&["image", "rm", &image]).code, 0);
        assert!(fixture
            .command(&["cancel", &holder])
            .status()
            .unwrap()
            .success());
        assert_pool_on_a(&fixture.running(&id));
        assert_eq!(
            fs::read_to_string(fixture.root().join("bin/builds"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn pool_image_build_copy_does_not_block_an_unrelated_start() {
        let fixture = Fixture::start(None, true);
        build(&fixture, false);
        let root = fixture.root();
        let cp = root.join("bin/cp");
        fs::write(&cp, format!("#!/bin/sh\nif [ \"$1\" = -a ]; then\n touch '{0}/bin/copying'\n i=0; while [ ! -e '{0}/bin/release' ] && [ $i -lt 160 ]; do sleep .02; i=$((i+1)); done\nfi\nexec /bin/cp \"$@\"\n", root.display())).unwrap();
        fs::set_permissions(cp, fs::Permissions::from_mode(0o755)).unwrap();
        let id = fixture.submit();
        let start = Instant::now();
        while !root.join("bin/copying").exists() {
            assert!(start.elapsed() < Duration::from_secs(3));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        let retained = fixture.runner(
            "a",
            &serde_json::json!({
                "verb": "runner-retain", "version": wrq_core::PROTOCOL_VERSION, "id": "", "after": 0
            }),
        );
        assert!(retained["error"].is_null(), "{retained}");
        let holder = admit_plain(&fixture);
        assert_pool_on_a(&fixture.running(&holder));
        assert!(
            !root.join("bin/builds").exists(),
            "start waited for build preparation"
        );
        fs::write(root.join("bin/release"), "").unwrap();
        assert!(fixture
            .command(&["cancel", &holder])
            .status()
            .unwrap()
            .success());
        assert_pool_on_a(&fixture.running(&id));
    }
}
