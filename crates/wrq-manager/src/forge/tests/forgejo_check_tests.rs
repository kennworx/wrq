use crate::forgejo_check::{check, instance_host};
use crate::forgejo_registration_tests::{connections, runner_json, INSTANCE, TOKEN, UUID};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc;
use wrq_core::{ForgejoConfig, HostConfig};
use wrq_runner::MockEngine;

/// A fake Forgejo that answers one request with `status` and `body`, and reports the request.
fn fake_forgejo(status: &'static str, body: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let count = stream.read(&mut request).unwrap_or(0);
        sender
            .send(String::from_utf8_lossy(&request[..count]).to_lowercase())
            .unwrap();
        let _sent = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    });
    (address.to_string(), receiver)
}

fn private(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The `[forgejo]` table with its secrets in `dir`; `api` is the API address.
fn config(dir: &Path, api: &str, registration: &str) -> ForgejoConfig {
    private(&dir.join("token"), "api-token-xyz\n");
    private(&dir.join("registration"), registration);
    HostConfig::parse(&format!(
        "[cpus]\ngeneral = [0,1]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n\
         [forges.forgejo]\nkind = 'forgejo'\napi_url = \"{api}\"\nscope = \"instance\"\ntoken_file = {:?}\n\
         registration_file = {:?}\n",
        dir.join("token"),
        dir.join("registration")
    ))
    .unwrap()
    .only_forgejo().unwrap().clone()
}

fn run(config: &ForgejoConfig) -> (bool, String) {
    let mut out = Vec::new();
    let ok = check(config, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(
        !text.contains(TOKEN) && !text.contains("api-token-xyz"),
        "{text}"
    );
    (ok, text)
}

#[test]
fn a_good_pair_of_secrets_says_ok_and_names_the_instance_and_uuid() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for registration in [connections(), runner_json()] {
        let (address, request) = fake_forgejo("200 OK", "[]");
        let (ok, text) = run(&config(
            dir.path(),
            &format!("http://{address}/api/v1"),
            &registration,
        ));
        assert!(ok, "{text}");
        assert!(text.contains(INSTANCE) && text.contains(UUID), "{text}");
        assert!(text.contains("ok"), "{text}");
        let request = request.recv().unwrap();
        assert!(
            request.starts_with("get /api/v1/admin/actions/runners/jobs"),
            "{request}"
        );
        assert!(
            request.contains("authorization: token api-token-xyz"),
            "{request}"
        );
    }
    let (_, text) = run(&config(
        dir.path(),
        "http://127.0.0.1:9/api/v1",
        &connections(),
    ));
    assert!(text.contains("`server.connections` YAML"), "{text}");
    let (_, text) = run(&config(
        dir.path(),
        "http://127.0.0.1:9/api/v1",
        &runner_json(),
    ));
    assert!(text.contains("`.runner` JSON"), "{text}");
}

#[test]
fn repository_scope_is_checked_after_the_admin_route() {
    assert_eq!(
        crate::forgejo::MissingRepositoryScope.to_string(),
        "token lacks read:repository"
    );
    for (status, body, expected) in [
        (
            "403 Forbidden",
            r#"{"message":"token does not have at least one of required scope(s): [read:repository]"}"#,
            false,
        ),
        ("200 OK", r#"{"id":1,"full_name":"owner/repo"}"#, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in [("200 OK", "[]"), (status, body)] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let count = stream.read(&mut request).unwrap();
                sender
                    .send(String::from_utf8_lossy(&request[..count]).to_string())
                    .unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let (ok, text) = run(&config(
            dir.path(),
            &format!("http://{address}/api/v1"),
            &connections(),
        ));
        assert_eq!(ok, expected, "{text}");
        assert!(receiver
            .recv()
            .unwrap()
            .starts_with("GET /api/v1/admin/actions/runners/jobs"));
        assert!(receiver
            .recv()
            .unwrap()
            .starts_with("GET /api/v1/repositories/1"));
        if !expected {
            assert!(
                text.contains("token lacks read:repository: CI project names rely on one-job logs"),
                "{text}"
            );
        }
    }
}

#[test]
fn forgejo_errors_are_said_as_they_are() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for (status, body, expected) in [
        (
            "401 Unauthorized",
            r#"{"message":"token does not have at least one of required scope(s): [read:admin]"}"#,
            "HTTP 401: token does not have at least one of required scope(s): [read:admin]",
        ),
        ("404 Not Found", "page not found", "HTTP 404"),
    ] {
        let (address, _request) = fake_forgejo(status, body);
        let (ok, text) = run(&config(
            dir.path(),
            &format!("http://{address}/api/v1"),
            &connections(),
        ));
        assert!(!ok, "{text}");
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("ok\n"), "{text}");
    }
}

#[test]
fn a_tls_fault_and_an_unreachable_instance_fail_the_check() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    // TLS to a server that speaks plain HTTP.
    let (address, _request) = fake_forgejo("200 OK", "[]");
    let (ok, text) = run(&config(
        dir.path(),
        &format!("https://{address}/api/v1"),
        &connections(),
    ));
    assert!(!ok && text.contains("request failed"), "{text}");
    // Nothing listens.
    let (ok, text) = run(&config(
        dir.path(),
        "http://127.0.0.1:9/api/v1",
        &connections(),
    ));
    assert!(!ok && text.contains("request failed"), "{text}");
}

#[test]
fn a_bad_registration_or_token_file_is_said_and_fails() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut forgejo = config(dir.path(), "http://127.0.0.1:9/api/v1", "server: [\n");
    let (ok, text) = run(&forgejo);
    assert!(
        !ok && text.contains("malformed") && text.contains("line"),
        "{text}"
    );
    // The API token is checked on its own: nothing listens, which is said too.
    assert!(text.contains("request failed"), "{text}");
    forgejo.token_file = dir.path().join("missing").to_string_lossy().into_owned();
    let (ok, text) = run(&forgejo);
    assert!(!ok && text.contains("token"), "{text}");
}

/// The config of a registration whose address is `https://git.test/` and a loopback API address,
/// with the network `forgejo`: a one-job reaches the instance by the card's address, so that is
/// the host `reach` looks for.
fn behind_a_name(dir: &Path) -> ForgejoConfig {
    let card = connections().replace(INSTANCE, "https://git.test/");
    let mut forgejo = config(dir, "http://127.0.0.1:9/api/v1", &card);
    forgejo.network = Some("forgejo".to_owned());
    forgejo
}

#[test]
fn reach_fixture_api_uses_a_loopback_ip_literal() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let forgejo = behind_a_name(dir.path());
    let uri: axum::http::Uri = forgejo.api_url.parse().unwrap();
    // A name triggers a real lookup that hangs 10 s in the gate's job container.
    let host: std::net::IpAddr = uri.host().unwrap().parse().unwrap();
    assert!(host.is_loopback());
}

#[test]
fn the_instance_name_answering_on_the_network_is_reachable() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    fake.docker(&["network", "create", "forgejo"]);
    fake.docker(&["create", "--name", "traefik", "alpine:3.20"]);
    fake.join_network("traefik", "forgejo", &["traefik", "git.test"]);
    fake.docker(&["create", "--name", "other", "alpine:3.20"]);
    fake.join_network("other", "forgejo", &["other"]);
    let (_, text) = run(&behind_a_name(dir.path()));
    assert!(
        text.contains("reach: git.test answers on network forgejo (container traefik): reachable"),
        "{text}"
    );
    fake.docker(&["rm", "--force", "traefik", "other"]);
    fake.docker(&["network", "rm", "forgejo"]);
}

#[test]
fn a_container_named_as_the_host_answers_without_an_alias() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    fake.docker(&["network", "create", "forgejo"]);
    fake.docker(&["create", "--name", "git.test", "alpine:3.20"]);
    fake.join_network("git.test", "forgejo", &[]);
    let (_, text) = run(&behind_a_name(dir.path()));
    assert!(
        text.contains("reach: git.test answers on network forgejo (container git.test): reachable"),
        "{text}"
    );
    fake.docker(&["rm", "--force", "git.test"]);
    fake.docker(&["network", "rm", "forgejo"]);
}

#[test]
fn a_name_nobody_answers_to_on_the_network_is_no_such_host() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    fake.docker(&["network", "create", "forgejo"]);
    let (ok, text) = run(&behind_a_name(dir.path()));
    assert!(!ok, "{text}");
    assert!(
        text.contains("reach: git.test has no container or alias on network forgejo: no such host"),
        "{text}"
    );
    fake.docker(&["network", "rm", "forgejo"]);
}

#[test]
fn a_network_that_is_not_there_is_said_as_docker_says_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let _fake = MockEngine::install();
    let (ok, text) = run(&behind_a_name(dir.path()));
    assert!(!ok, "{text}");
    assert!(
        text.contains("reach: network forgejo:") && text.contains("No such network: forgejo"),
        "{text}"
    );
}

#[test]
fn without_a_network_the_check_says_nothing_of_reach_and_asks_docker_nothing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    let (_, text) = run(&config(
        dir.path(),
        "http://127.0.0.1:9/api/v1",
        &connections(),
    ));
    assert!(!text.contains("reach"), "{text}");
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn reach_looks_for_the_host_of_the_registration_not_of_the_api_address() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    fake.docker(&["network", "create", "forgejo"]);
    // Only the API address's host (`127.0.0.1`) answers: the card's host (`git.test`) does not.
    fake.docker(&["create", "--name", "proxy", "alpine:3.20"]);
    fake.join_network("proxy", "forgejo", &["proxy", "127.0.0.1"]);
    let (ok, text) = run(&behind_a_name(dir.path()));
    assert!(!ok, "{text}");
    assert!(
        text.contains("reach: git.test has no container or alias on network forgejo: no such host"),
        "{text}"
    );
    fake.docker(&["rm", "--force", "proxy"]);
    fake.docker(&["network", "rm", "forgejo"]);
}

#[test]
fn without_a_readable_registration_reach_has_no_host_to_look_for() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = MockEngine::install();
    let mut forgejo = behind_a_name(dir.path());
    forgejo.registration_file = dir.path().join("missing").to_string_lossy().into_owned();
    let (ok, text) = run(&forgejo);
    assert!(!ok, "{text}");
    assert!(
        text.contains("reach: no registration to name the host to look for"),
        "{text}"
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn the_instance_host_is_the_name_without_scheme_user_port_or_path() {
    for (api, host) in [
        ("https://git.example.test/api/v1", "git.example.test"),
        ("http://git.example.test:3000/api/v1", "git.example.test"),
        ("https://user@git.example.test:3000", "git.example.test"),
        ("git.example.test/api/v1", "git.example.test"),
    ] {
        assert_eq!(instance_host(api), host, "{api}");
    }
}
