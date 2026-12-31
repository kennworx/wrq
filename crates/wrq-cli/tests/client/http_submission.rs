use crate::*;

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
    let mut reply = wrq_manager::Response {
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

// r[verify api.submit-retry]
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
