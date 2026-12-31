use super::{config_path, missing_runner, resolve, set, show, Source};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    let map: HashMap<&str, &str> = pairs.iter().copied().collect();
    move |name| map.get(name).map(|value| (*value).to_owned())
}

fn file_with(text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

#[test]
fn nothing_set_gives_the_defaults() {
    let settings = resolve(None, &env(&[]), None).unwrap();
    assert_eq!(settings.context.value, "default");
    assert_eq!(settings.runner.value, "wrq-runner");
    assert_eq!(settings.context.source, Source::Default);
    assert_eq!(settings.runner.source, Source::Default);
}

// r[verify client.context]
#[test]
fn the_flag_beats_the_environment_beats_the_file_beats_the_default() {
    let (_dir, path) = file_with("context = \"from-file\"\nrunner = \"runner-file\"\n");
    let vars = env(&[
        ("WRQ_CONTEXT", "from-env"),
        ("WRQ_RUNNER_CONTAINER", "runner-env"),
    ]);
    let flag = resolve(Some("from-flag".into()), &vars, Some(&path)).unwrap();
    assert_eq!(
        (flag.context.value.as_str(), &flag.context.source),
        ("from-flag", &Source::Flag)
    );
    let env_wins = resolve(None, &vars, Some(&path)).unwrap();
    assert_eq!(
        (env_wins.context.value.as_str(), &env_wins.context.source),
        ("from-env", &Source::Env)
    );
    assert_eq!(env_wins.runner.value, "runner-env");
    assert_eq!(env_wins.runner.source, Source::Env);
    let file_wins = resolve(None, &env(&[]), Some(&path)).unwrap();
    assert_eq!(file_wins.context.value, "from-file");
    assert_eq!(file_wins.context.source, Source::File(path.clone()));
    assert_eq!(file_wins.runner.value, "runner-file");
    // A key the file lacks falls through to the default, with the file present.
    let (_other, partial) = file_with("context = \"only\"\n");
    let settings = resolve(None, &env(&[]), Some(&partial)).unwrap();
    assert_eq!(settings.runner.source, Source::Default);
}

#[test]
fn an_empty_environment_value_counts_as_unset() {
    let settings = resolve(
        None,
        &env(&[("WRQ_CONTEXT", ""), ("WRQ_RUNNER_CONTAINER", "")]),
        None,
    )
    .unwrap();
    assert_eq!(settings.context.source, Source::Default);
    assert_eq!(settings.runner.source, Source::Default);
}

#[test]
fn a_source_reads_as_flag_env_file_path_or_default() {
    let shown = [
        Source::Flag,
        Source::Env,
        Source::File("/c/wrq/config.toml".into()),
        Source::Default,
    ]
    .map(|source| source.to_string());
    assert_eq!(shown, ["flag", "env", "file /c/wrq/config.toml", "default"]);
}

#[test]
fn a_missing_file_is_fine() {
    let path = Path::new("../../tmp/no-such-dir/config.toml");
    let settings = resolve(None, &env(&[]), Some(path)).unwrap();
    assert_eq!(settings.context.source, Source::Default);
}

#[test]
fn a_malformed_file_is_an_error_that_names_the_line() {
    let (_dir, path) = file_with("context = \"host\"\nrunner = = oops\n");
    let error = format!("{:#}", resolve(None, &env(&[]), Some(&path)).unwrap_err());
    assert!(error.contains(&path.display().to_string()), "{error}");
    assert!(error.contains("line 2"), "{error}");
}

#[test]
fn an_unknown_key_or_a_bad_name_is_an_error() {
    let (_dir, unknown) = file_with("contxt = \"host\"\n");
    let error = format!(
        "{:#}",
        resolve(None, &env(&[]), Some(&unknown)).unwrap_err()
    );
    assert!(
        error.contains("contxt") && error.contains("line 1"),
        "{error}"
    );
    let (_dir, bad) = file_with("context = \"a b\"\n");
    let error = format!("{:#}", resolve(None, &env(&[]), Some(&bad)).unwrap_err());
    assert!(
        error.contains("context") && error.contains("a b"),
        "{error}"
    );
}

#[test]
fn an_unreadable_file_is_an_error() {
    // A directory where the file should be.
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let error = format!(
        "{:#}",
        resolve(None, &env(&[]), Some(dir.path())).unwrap_err()
    );
    assert!(error.contains(&dir.path().display().to_string()), "{error}");
}

#[test]
fn set_writes_the_file_and_resolve_reads_it_back() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("deeper/wrq/config.toml");
    set(&path, "context", "host").unwrap();
    set(&path, "runner", "wrq-two").unwrap();
    set(&path, "context", "ssh-host").unwrap();
    let settings = resolve(None, &env(&[]), Some(&path)).unwrap();
    assert_eq!(settings.context.value, "ssh-host");
    assert_eq!(settings.runner.value, "wrq-two");
    assert_eq!(settings.runner.source, Source::File(path));
}

#[test]
fn owner_defaults_to_the_client_user_and_can_be_set() {
    let (_dir, path) = file_with("context = 'local'\n");
    let lookup = env(&[("USER", "local-user")]);
    let defaults = resolve(None, &lookup, Some(&path)).unwrap();
    let mut text = Vec::new();
    show(&defaults, false, &mut text).unwrap();
    assert!(String::from_utf8(text)
        .unwrap()
        .contains("owner = local-user (from default)"));

    set(&path, "owner", "guest").unwrap();
    set(&path, "runner", "another-runner").unwrap();
    let configured = resolve(None, &lookup, Some(&path)).unwrap();
    let mut json = Vec::new();
    show(&configured, true, &mut json).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(json["owner"]["value"], "guest");
    assert_eq!(json["context"]["value"], "local");
}

#[test]
fn url_can_be_set_and_shown() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("config.toml");
    set(&path, "url", "https://wrq.example.test").unwrap();
    let settings = resolve(None, &env(&[]), Some(&path)).unwrap();
    let mut output = Vec::new();
    super::show(&settings, false, &mut output).unwrap();
    assert!(String::from_utf8(output)
        .unwrap()
        .contains("https://wrq.example.test"));
}

#[test]
fn set_refuses_a_bad_key_or_value_and_a_malformed_file_and_writes_nothing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("config.toml");
    assert!(set(&path, "colour", "red")
        .unwrap_err()
        .to_string()
        .contains("colour"));
    assert!(set(&path, "context", "").is_err());
    assert!(set(&path, "context", "a\"b").is_err());
    assert!(!path.exists());
    std::fs::write(&path, "context = = x\n").unwrap();
    assert!(set(&path, "context", "host").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "context = = x\n");
}

#[test]
fn the_file_is_under_xdg_config_home_else_home() {
    let xdg = env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")]);
    assert_eq!(config_path(&xdg), Some("/x/wrq/config.toml".into()));
    let home = env(&[("HOME", "/h")]);
    assert_eq!(
        config_path(&home),
        Some("/h/.config/wrq/config.toml".into())
    );
    let empty = env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")]);
    assert_eq!(
        config_path(&empty),
        Some("/h/.config/wrq/config.toml".into())
    );
    assert_eq!(config_path(&env(&[])), None);
}

#[test]
fn the_missing_runner_message_names_the_context_its_source_the_daemon_and_the_fix() {
    let settings = resolve(None, &env(&[]), None).unwrap();
    assert_eq!(
        missing_runner(&settings, Some("unix:///run/podman.sock")),
        "context `default` (from default) points at unix:///run/podman.sock and has no container wrq-runner; set it with `wrq config set context <name>`"
    );
    let flagged = resolve(Some("far".into()), &env(&[]), None).unwrap();
    assert!(missing_runner(&flagged, None)
        .starts_with("context `far` (from flag) points at an unknown daemon and has no container"));
}

#[test]
fn auth_token_round_trip_permissions_and_env_override() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token_path = dir.path().join("wrq").join("token");
    assert!(!super::clear_auth_token_at(&token_path).unwrap());
    assert_eq!(
        super::load_auth_token_with(&env(&[]), Some(&token_path)),
        None
    );

    super::save_auth_token_at(&token_path, "tok-from-file").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        super::load_auth_token_with(&env(&[]), Some(&token_path)).as_deref(),
        Some("tok-from-file")
    );
    assert_eq!(
        super::load_auth_token_with(&env(&[("WRQ_TOKEN", "tok-from-env")]), Some(&token_path))
            .as_deref(),
        Some("tok-from-env")
    );
    assert!(super::clear_auth_token_at(&token_path).unwrap());
    assert_eq!(
        super::load_auth_token_with(&env(&[]), Some(&token_path)),
        None
    );
    // Error paths: a directory cannot be removed as a file or written as a file.
    assert!(super::clear_auth_token_at(dir.path()).is_err());
    assert!(super::save_auth_token_at(dir.path(), "tok").is_err());
}
