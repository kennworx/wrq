#[test]
fn an_unknown_command_exits_with_a_usage_error() {
    let out = wrq(&["no-such-command"]);
    assert_eq!(out.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-command"));
}

#[test]
fn help_exits_successfully() {
    let out = wrq(&["--help"]);
    assert!(out.status.success());
}

#[test]
fn a_call_executes_in_the_container_named_by_the_environment() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let log = dir.path().join("args");
    let docker = dir.path().join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\necho \"$@\" >> \"$FAKE_DOCKER_LOG\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    for (name, expected) in [
        (None, "wrq-runner"),
        (Some("wrq-acceptance"), "wrq-acceptance"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
        command
            .args(["ls", "--all"])
            .env("PATH", &path)
            .env("FAKE_DOCKER_LOG", &log)
            .env("WRQ_CONTEXT", "host")
            .env("XDG_CONFIG_HOME", dir.path())
            .env("WRQ_RECONNECT_SECS", "0")
            .env_remove("WRQ_RUNNER_CONTAINER");
        if let Some(name) = name {
            command.env("WRQ_RUNNER_CONTAINER", name);
        }
        command.output().unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.lines()
                .last()
                .unwrap()
                .starts_with(&format!("--context host exec -i {expected} wrq vm ")),
            "{text}"
        );
    }
}

/// A `wrq` whose config file is `home/wrq/config.toml` and whose `docker` is `fake`'s.
fn configured(home: &std::path::Path, fake: &DockerStub, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    command
        .args(args)
        .env("XDG_CONFIG_HOME", home)
        .env("PATH", fake.path())
        .env("WRQ_RECONNECT_SECS", "0")
        .env_remove("WRQ_CONTEXT")
        .env_remove("WRQ_RUNNER_CONTAINER");
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn config_show_names_where_each_value_came_from() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let show = |args: &[&str], env: &[(&str, &str)]| {
        let mut command = configured(home.path(), &fake, args);
        command.env("USER", "client-user").envs(env.iter().copied());
        text(&command.output().unwrap().stdout)
    };
    assert_eq!(
        show(&["config", "show"], &[]),
        "context = default (from default)\nrunner = wrq-runner (from default)\nurl =  (from default)\nowner = client-user (from default)\n"
    );
    let set = configured(home.path(), &fake, &["config", "set", "context", "filed"])
        .output()
        .unwrap();
    assert!(set.status.success(), "{}", text(&set.stderr));
    let file = home.path().join("wrq/config.toml");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "context = \"filed\"\n"
    );
    let from_file = format!(
        "context = filed (from file {})\nrunner = wrq-runner (from default)\nurl =  (from default)\nowner = client-user (from default)\n",
        file.display()
    );
    assert_eq!(show(&["config", "show"], &[]), from_file);
    assert!(show(&["config", "show"], &[("WRQ_CONTEXT", "envy")])
        .starts_with("context = envy (from env)\n"));
    assert!(show(
        &["--context", "flagged", "config", "show"],
        &[("WRQ_CONTEXT", "envy")]
    )
    .starts_with("context = flagged (from flag)\n"));
    let json: serde_json::Value =
        serde_json::from_str(&show(&["config", "show", "--json"], &[])).unwrap();
    assert_eq!(json["context"]["value"], "filed");
    assert_eq!(json["runner"]["source"], "default");
    // The CI scripts read the first line's shape with sed: `value` first.
    assert!(
        show(&["config", "show", "--json"], &[]).starts_with("{\"context\":{\"value\":\"filed\"")
    );
}

#[test]
fn config_owner_defaults_to_the_client_account_without_login_variables() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let account = Command::new("id").arg("-un").output().unwrap();
    assert!(account.status.success());
    let account = text(&account.stdout);
    assert!(!account.trim().is_empty());
    let output = configured(home.path(), &fake, &["config", "show", "--json"])
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env_remove("USER")
        .env_remove("LOGNAME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["owner"]["value"], account.trim());
    assert_eq!(json["owner"]["source"], "default");
}

#[test]
fn a_malformed_config_file_is_refused_naming_its_line() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        "context = \"host\"\nrunner =\n",
    )
    .unwrap();
    let out = configured(home.path(), &fake, &["config", "show"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(
        text(&out.stderr).contains("line 2"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_missing_runner_is_explained_with_the_context_its_source_and_the_daemon() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["ls", "--all"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    let said = text(&out.stderr);
    assert!(
        said.contains("context `default` (from default) points at unix:///fake/docker.sock and has no container wrq-runner; set it with `wrq config set context <name>`"),
        "{said}"
    );
    let out = configured(home.path(), &fake, &["--context", "far", "ls", "--all"])
        .output()
        .unwrap();
    assert!(text(&out.stderr).contains("context `far` (from flag) points at"));
}

#[test]
fn config_check_says_in_words_whether_the_runner_was_found() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["config", "check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    let said = text(&out.stdout);
    assert!(said.contains("has no container wrq-runner"), "{said}");
    assert!(said.contains("sees no containers at all"), "{said}");
    fake.add_container("other");
    let said = text(
        &configured(home.path(), &fake, &["config", "check"])
            .output()
            .unwrap()
            .stdout,
    );
    assert!(said.contains("that context sees: other"), "{said}");
    fake.add_container("wrq-runner");
    let out = configured(home.path(), &fake, &["config", "check"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        text(&out.stdout),
        "found container wrq-runner on context `default` (from default)\n"
    );
    fake.clear_containers();
}

#[test]
fn config_check_reports_a_daemon_that_does_not_answer_and_set_needs_a_home() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let docker = dir.path().join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\necho 'Cannot connect to the Docker daemon' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["--context", "far", "config", "check"])
        .env("PATH", &path)
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stdout),
        "cannot ask context `far` (from flag): Cannot connect to the Docker daemon\n"
    );
    // No docker program at all: words, not the OS error.
    let none = tempfile::tempdir_in("../../tmp").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "check"])
        .env("PATH", none.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stdout),
        "cannot run docker: is it installed and on PATH?\n"
    );
    // Neither XDG_CONFIG_HOME nor HOME: there is no file to write.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "set", "context", "host"])
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(text(&out.stderr).contains("XDG_CONFIG_HOME or HOME"));
}
