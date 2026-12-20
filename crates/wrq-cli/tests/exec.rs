//! Exercise the supervisor command with controlled engine processes, without Docker.
use std::{fs, os::unix::fs::PermissionsExt, process::Command};
use wrq_core::Engine;
use wrq_runner::{ExecFacts, ExecRequest};

#[test]
fn quint_preparation_completes_when_output_reader_is_blocked() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let engines = root.join("engines");
    fs::create_dir(&engines).unwrap();
    fs::write(engines.join("tlx.rev"), "pinned").unwrap();
    fs::write(engines.join("quint.rev"), "fork").unwrap();
    fs::write(engines.join("apalache.version"), "version").unwrap();
    for (name, script) in [("quint", "#!/bin/sh\ndd if=/dev/zero bs=1024 count=1024 2>/dev/null\nmkdir -p state/emit\ntouch state/emit/holder_Quint.tla state/emit/holder_Quint.cfg\n"), ("tlx", "#!/bin/sh\nexit 0\n")] {
        fs::write(engines.join(name), script).unwrap();
        fs::set_permissions(engines.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let request = ExecRequest {
        quint: Some(wrq_runner::QuintPrepare {
            model: "holder.qnt".into(),
            module: "holder".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: Engine::Tlx,
        autosymmetry: true,
        spec: "holder_Quint".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 128,
        cap_secs: 2,
        disk_cap_bytes: None,
        identity: "tlx pinned; quint fork; apalache version".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        root.join("exec.json"),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("exec")
        .arg(&root)
        .arg("--engines")
        .arg(&engines)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            break None;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    assert!(
        status.is_some_and(|status| status.success()),
        "blocked output prevented preparation"
    );
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.output_truncated);
    assert_eq!(facts.exit_status, Some(0));
}

#[test]
fn exec_enforces_cap_with_a_blocked_output_reader() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let engines = root.join("engines");
    fs::create_dir(&engines).unwrap();
    fs::write(engines.join("tlx.rev"), "pinned").unwrap();
    let program = engines.join("tlx");
    fs::write(&program, "#!/bin/sh\necho $$ > state/engine.pid\ndd if=/dev/zero bs=1024 count=1024 2>/dev/null\nmkdir -p state/scratch/checkpoint\ntouch state/scratch/checkpoint/MANIFEST\nprintf '\\nCheckpointing completed.\\n'\nexec sleep 20\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let request = ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        // The cap is already reached; the checkpoint follows the blocked output.
        prior_running_ms: 1_000,
        recovery: None,
        engine: Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 128,
        cap_secs: 1,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        root.join("exec.json"),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("exec")
        .arg(&root)
        .arg("--engines")
        .arg(&engines)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let ended = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    if ended.is_none() {
        let pid = fs::read_to_string(root.join("state/engine.pid")).unwrap();
        let _killed = Command::new("kill")
            .args(["-KILL", pid.trim()])
            .status()
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(
        ended.is_some_and(|status| status.success()),
        "blocked output held the supervisor beyond its one-second cap"
    );
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    assert!(facts.output_truncated);
    assert_eq!(facts.signal, Some(9));
}

#[test]
fn exec_checks_identity_and_records_child_status_for_both_engines() {
    fs::create_dir_all("../../tmp").unwrap();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let engines = root.join("engines");
    fs::create_dir_all(engines.join("jars")).unwrap();
    fs::create_dir_all(root.join("lib/2")).unwrap();
    fs::create_dir_all(root.join("lib/10")).unwrap();
    for name in ["tla2tools.jar", "CommunityModules-deps.jar"] {
        fs::write(engines.join("jars").join(name), name).unwrap();
    }
    fs::write(engines.join("tlx.rev"), "pinned\n").unwrap();
    for name in ["tlx", "java"] {
        let path = engines.join(name);
        fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$@\"\necho 'Error: Invariant Safety is violated.'\nexit 12\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for engine in [Engine::Tlx, Engine::Tlc] {
        let identity = if engine == Engine::Tlx {
            "tlx pinned".into()
        } else {
            format!(
                "tlc {}",
                wrq_core::jar_version(&engines.join("jars")).unwrap()
            )
        };
        let request = ExecRequest {
            quint: None,
            prior_levels: Vec::new(),
            prior_running_ms: 0,
            recovery: None,
            engine,
            autosymmetry: true,
            spec: "Tiny".into(),
            options: vec![],
            cpus: 2,
            memory_mib: 128,
            cap_secs: 10,
            disk_cap_bytes: None,
            identity,
            simulate: None,
            continue_on_error: false,
            coverage: None,
            env: std::collections::BTreeMap::new(),
        };
        fs::write(
            root.join("exec.json"),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .arg("exec")
            .arg(&root)
            .arg("--engines")
            .arg(&engines)
            .env(
                "PATH",
                format!("{}:{}", engines.display(), std::env::var("PATH").unwrap()),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let facts: ExecFacts =
            serde_json::from_slice(&fs::read(root.join("state/facts.json")).unwrap()).unwrap();
        assert_eq!(facts.exit_status, Some(12));
        assert!(String::from_utf8_lossy(&output.stdout).contains("-checkpoint\n1\n"));
        let log = String::from_utf8_lossy(&output.stdout);
        assert!(
            log.find("lib/2").unwrap() < log.find("lib/10").unwrap(),
            "EXTENDS directories must keep their numeric package order: {log}"
        );
    }
    fs::remove_file(root.join("state/facts.json")).unwrap();
    fs::write(engines.join("tlx.rev"), "changed").unwrap();
    let mut request: ExecRequest =
        serde_json::from_slice(&fs::read(root.join("exec.json")).unwrap()).unwrap();
    request.engine = Engine::Tlx;
    request.identity = "tlx pinned".into();
    fs::write(
        root.join("exec.json"),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("exec")
        .arg(&root)
        .arg("--engines")
        .arg(&engines)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("identity differs"));
    assert!(!root.join("state/facts.json").exists());
}
