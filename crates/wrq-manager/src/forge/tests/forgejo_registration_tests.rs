use crate::forgejo_registration::{Format, Registration};
use std::os::unix::fs::PermissionsExt;

pub(crate) const UUID: &str = "11111111-2222-3333-4444-555555555555";
pub(crate) const TOKEN: &str = "tok-0123456789abcdef";
pub(crate) const INSTANCE: &str = "https://git.example.test/";

/// The connections YAML the Forgejo UI hands out.
pub(crate) fn connections() -> String {
    format!(
        "server:\n  connections:\n    forgejo:\n      url: {INSTANCE}\n      uuid: {UUID}\n      token: {TOKEN}\n"
    )
}

/// The `.runner` JSON `forgejo-runner register` writes.
pub(crate) fn runner_json() -> String {
    format!(
        r#"{{"id":7,"uuid":"{UUID}","name":"wrq-host1","token":"{TOKEN}","address":"{INSTANCE}","labels":["wrq-ci:docker://x"]}}"#
    )
}

/// The `.runner` JSON as the owner's secret has it: the labels are wrq's config, not the card's.
pub(crate) fn runner_json_without_labels() -> String {
    format!(
        r#"{{"id":7,"uuid":"{UUID}","name":"wrq-host1","token":"{TOKEN}","address":"{INSTANCE}"}}"#
    )
}

/// The connections YAML with labels of its own.
pub(crate) fn connections_with_labels() -> String {
    format!("{}      labels:\n        - own:docker://y\n", connections())
}

// r[verify ci.named-registration]
#[test]
fn pool_forgejo_named_registration_rejects_paths() {
    for name in ["", ".", "../card", "/run/secrets/card", "card\n"] {
        let error = Registration::read_named(name).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid Forgejo registration secret name"
        );
    }
}

#[test]
fn the_labels_of_a_registration_are_read_and_may_be_absent() {
    let labels = |text: String| Registration::parse(&text).unwrap().labels;
    assert_eq!(labels(runner_json()), ["wrq-ci:docker://x"]);
    assert_eq!(labels(connections_with_labels()), ["own:docker://y"]);
    assert_eq!(labels(runner_json_without_labels()), Vec::<String>::new());
    assert_eq!(labels(connections()), Vec::<String>::new());
}

#[test]
fn the_connections_yaml_is_read() {
    let registration = Registration::parse(&connections()).unwrap();
    assert_eq!(registration.format, Format::Connections);
    assert_eq!(registration.instance, INSTANCE);
    assert_eq!(registration.uuid, UUID);
    assert_eq!(registration.token(), TOKEN);
}

#[test]
fn the_runner_json_is_read() {
    let registration = Registration::parse(&runner_json()).unwrap();
    assert_eq!(registration.format, Format::Runner);
    assert_eq!(registration.instance, INSTANCE);
    assert_eq!(registration.uuid, UUID);
    assert_eq!(registration.token(), TOKEN);
    assert!(Format::Runner.to_string().contains(".runner"));
    assert!(Format::Connections.to_string().contains("connections"));
}

#[test]
fn a_malformed_file_is_refused_with_its_line_and_never_shows_a_value() {
    let broken_yaml =
        format!("server:\n  connections:\n    forgejo: [{TOKEN}\n      uuid: {UUID}\n");
    let broken_json = format!("{{\"token\":\"{TOKEN}\",\n \"uuid\" \"{UUID}\"}}");
    for (text, line) in [(&broken_yaml, "line 4"), (&broken_json, "line 2")] {
        let error = format!("{:#}", Registration::parse(text).unwrap_err());
        assert!(error.contains("malformed"), "{error}");
        assert!(error.contains(line), "{error}");
        assert!(!error.contains(TOKEN) && !error.contains(UUID), "{error}");
    }
}

#[test]
fn a_file_with_a_key_missing_names_the_key() {
    let yaml_without = |key: &str| {
        connections()
            .lines()
            .filter(|line| !line.contains(key))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for key in ["url", "uuid", "token"] {
        let error = Registration::parse(&yaml_without(&format!("{key}:"))).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("`server.connections.forgejo.{key}` is missing")
        );
    }
    let token_url = connections().replace("token:", "token_url:");
    assert!(Registration::parse(&token_url)
        .unwrap_err()
        .to_string()
        .contains("`server.connections.forgejo.token` is missing"));
    for text in [
        "runner:\n  capacity: 1\n".to_owned(),
        "server:\n  connections: {}\n".to_owned(),
        format!("{}    other:\n      url: u\n", connections()),
        runner_json().replace("\"token\"", "\"tok\""),
        runner_json().replace(&format!("\"{UUID}\""), "5"),
    ] {
        let error = format!("{:#}", Registration::parse(&text).unwrap_err());
        assert!(!error.contains(TOKEN) && !error.contains(UUID), "{error}");
    }
}

#[test]
fn the_debug_output_never_shows_the_token() {
    let registration = Registration::parse(&connections()).unwrap();
    let shown = format!("{registration:?}");
    assert!(shown.contains(UUID) && !shown.contains(TOKEN), "{shown}");
}

#[test]
fn a_registration_file_must_be_private() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("registration");
    Registration::read(&path).unwrap_err();
    std::fs::write(&path, connections()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = Registration::read(&path).unwrap_err().to_string();
    assert!(error.contains("mode 600"), "{error}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(Registration::read(&path).unwrap().uuid, UUID);
}
