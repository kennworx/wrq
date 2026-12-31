fn tla_submit_wait_cache_and_restart(cases: &[(&str, &str, i32, &str)]) {
    let rev = include_str!("../../../../just/deps/tlx.rev").trim();
    let mut fixture = Fixture::with_host(&format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='{rev}'"));
    let _ = fixture.docker.as_ref().unwrap().tla_image(None);
    fs::create_dir(fixture.root().join("model")).unwrap();
    fs::write(
        fixture.root().join("model/Tiny.tla"),
        include_str!("../../../wrq-runner/tests/fixtures/tla/Tiny.tla"),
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
        if self.docker.is_none() {
            owned::remove_runner_objects(
                &root.join("state/attempts"),
                &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
            );
        } else if root.join("state/builds").exists() {
            self.clean_build_images();
        }
        assert!(
            stopped.success() || (self.scenario_deadline.is_some() && std::thread::panicking()),
            "{}",
            fs::read_to_string(root.join("server.log")).unwrap()
        );
    }
}
