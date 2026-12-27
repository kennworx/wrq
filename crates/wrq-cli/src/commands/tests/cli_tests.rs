use std::io::{self, Write};
use std::process::ExitCode;

use crate::cli::{parse as parse_with_context, run, version_line, Command, QueueCommand};

fn parse<const N: usize>(args: [&str; N]) -> Result<Command, clap::Error> {
    parse_with_context(args).map(|(command, _context)| command)
}

/// A writer whose every write fails, for the output-error path.
struct Broken;

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn version_does_not_load_the_system_trust_store() {
    assert_eq!(
        wrq_coordinator::http_tls::trust_store_time(),
        std::time::Duration::ZERO
    );
    let command = parse(["wrq", "version"]).unwrap();
    assert_eq!(run(&command, &mut Vec::new()), ExitCode::SUCCESS);
    assert_eq!(
        wrq_coordinator::http_tls::trust_store_time(),
        std::time::Duration::ZERO
    );
}

#[test]
fn manager_and_watchdog_subcommands_and_aliases_parse() {
    assert!(matches!(
        parse(["wrqd", "manager"]).unwrap(),
        Command::Coordinate { .. }
    ));
    assert!(matches!(
        parse(["wrqd", "coordinate"]).unwrap(),
        Command::Coordinate { .. }
    ));
    assert!(matches!(
        parse(["wrqd", "watchdog", "--state-dir", "/tmp/w"]).unwrap(),
        Command::PlacementExpiry { .. }
    ));
    assert!(matches!(
        parse(["wrqd", "placement-expiry", "--state-dir", "/tmp/w"]).unwrap(),
        Command::PlacementExpiry { .. }
    ));
}

#[test]
fn status_accepts_a_job_id() {
    assert!(parse(["wrq", "status", "job-1"]).is_ok());
}

#[test]
fn status_accepts_no_job_id() {
    assert!(parse(["wrq", "status"]).is_ok());
}

#[test]
fn foreground_submission_is_only_run() {
    assert!(crate::client::is_foreground(
        &parse(["wrq", "run", "gate"]).unwrap()
    ));
    assert!(!crate::client::is_foreground(
        &parse(["wrq", "submit", "gate"]).unwrap()
    ));
}

#[test]
fn image_prune_flags_parse() {
    for args in [
        vec!["wrq", "images", "prune"],
        vec!["wrq", "images", "prune", "--dry-run", "--json"],
        vec!["wrq", "images", "prune", "--yes"],
    ] {
        parse_with_context(args).unwrap();
    }
}

#[test]
fn adoption_flags_include_dangling_and_age() {
    parse_with_context([
        "wrq",
        "images",
        "prune",
        "--adopt-unlabelled",
        "--yes",
        "--min-age",
        "24h",
        "--dangling",
    ])
    .unwrap();
}

#[test]
fn base_image_prune_rejects_an_explicit_minimum_age() {
    let args = ["wrq", "images", "prune", "--base-images", "--yes"];
    let fake = super::vm_stub::VmExecStub::on_path();
    let reply = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        image_plan: Some(wrq_runner::ImagePrunePreview::default()),
        ..Default::default()
    };
    std::env::set_var("WRQ_RUNNER_CONTAINER", "base-prune");
    fake.vm_response(
        "base-prune",
        "images-base-plan",
        &serde_json::to_string(&reply).unwrap(),
    );
    let run = |command| {
        crate::client::execute_with_stop(
            &command,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false),
        )
    };
    fake.vm_response(
        "base-prune",
        "images-base-prune",
        &serde_json::to_string(&reply).unwrap(),
    );
    let partial = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        code: 70,
        error: Some("could not acknowledge fence".into()),
        image_plan: Some(wrq_runner::ImagePrunePreview {
            text: "removed localhost/checker:v1\n".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    fake.vm_response(
        "base-prune",
        "images-base-prune",
        &serde_json::to_string(&partial).unwrap(),
    );
    let mut out = Vec::new();
    assert_eq!(
        crate::client::execute_with_stop(
            &parse(args).unwrap(),
            &mut out,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        70
    );
    assert_eq!(out, b"removed localhost/checker:v1\n");
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains("images-base-prune")));
    assert_eq!(
        run(parse(["wrq", "images", "prune", "--base-images"]).unwrap()).unwrap(),
        0
    );
    fake.vm_response(
        "base-prune",
        "images-base-clear",
        &serde_json::to_string(&reply).unwrap(),
    );
    assert_eq!(
        run(parse([
            "wrq",
            "images",
            "prune",
            "--host",
            "local",
            "--clear-fence",
            "batch"
        ])
        .unwrap())
        .unwrap(),
        0
    );
    fake.vm_response(
        "base-prune",
        "images-base-clear-intake",
        &serde_json::to_string(&reply).unwrap(),
    );
    let clear = ["wrq", "images", "prune", "--clear-intake", "pool-token"];
    assert!(parse(clear).is_err());
    assert_eq!(
        run(parse([
            "wrq",
            "images",
            "prune",
            "--clear-intake",
            "pool-token",
            "--host",
            "local"
        ])
        .unwrap())
        .unwrap(),
        0
    );
    assert!(parse_with_context(clear.into_iter().chain([
        "--host",
        "local",
        "--clear-fence",
        "batch"
    ]))
    .is_err());
    let error = parse_with_context(args.into_iter().chain(["--min-age", "48h"])).unwrap_err();
    assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
}

#[test]
fn image_prune_yes_is_refused_before_transport() {
    let command = parse(["wrq", "images", "prune", "--yes"]).unwrap();
    let mut out = Vec::new();
    assert_eq!(run(&command, &mut out), ExitCode::from(2));
    assert!(out.is_empty());
}

#[test]
fn the_version_command_parses() {
    assert_eq!(
        parse(["wrq", "version"]).unwrap(),
        Command::Version {
            check: false,
            runner: false,
            all: false,
            long: false,
        }
    );
    assert_eq!(
        parse(["wrq", "version", "--check"]).unwrap(),
        Command::Version {
            check: true,
            runner: false,
            all: false,
            long: false,
        }
    );
}

#[test]
fn the_version_command_can_ask_the_runner_but_not_together_with_check() {
    assert_eq!(
        parse(["wrq", "version", "--runner"]).unwrap(),
        Command::Version {
            check: false,
            runner: true,
            all: false,
            long: false,
        }
    );
    parse(["wrq", "version", "--runner", "--check"]).unwrap_err();
}

#[test]
fn version_check_prints_the_facts_a_switch_checks_against_the_manifest() {
    let mut out = Vec::new();
    assert_eq!(
        run(
            &Command::Version {
                check: true,
                runner: false,
                all: false,
                long: false,
            },
            &mut out
        ),
        ExitCode::SUCCESS
    );
    let said: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(said["protocol"], wrq_core::PROTOCOL_VERSION);
    assert_eq!(said["ledger_schema"], wrq_coordinator::LEDGER_SCHEMA);
    assert_eq!(said["handover"], true);
}

#[test]
fn the_reload_command_parses() {
    assert_eq!(parse(["wrq", "reload"]).unwrap(), Command::Reload);
}

#[test]
fn an_unknown_command_is_a_parse_error() {
    parse(["wrq", "no-such-command"]).unwrap_err();
}

#[test]
fn priority_accepts_signed_numbers_and_requires_a_job() {
    assert_eq!(
        parse(["wrq", "priority", "job-1", "-10"]).unwrap(),
        Command::Priority {
            id: "job-1".into(),
            priority: -10
        }
    );
    parse(["wrq", "priority", "job-1"]).unwrap_err();
}

#[test]
fn no_command_is_a_parse_error() {
    parse(["wrq"]).unwrap_err();
}

#[test]
fn the_version_line_names_the_crate_and_protocol_version() {
    let version = wrq_coordinator::built_version();
    let protocol = wrq_core::PROTOCOL_VERSION;
    assert_eq!(
        crate::cli::version_line_with_build(true, None),
        format!("wrq {version} (protocol {protocol}, build unknown build (reinstall with just install))")
    );
    assert_eq!(
        crate::cli::version_line_with_build(true, Some("b4cc405")),
        format!("wrq {version} (protocol {protocol}, build b4cc405)")
    );
}

#[test]
fn running_the_version_command_prints_the_version_line() {
    let mut out = Vec::new();
    let code = run(
        &Command::Version {
            check: false,
            runner: false,
            all: false,
            long: false,
        },
        &mut out,
    );
    assert_eq!(code, ExitCode::SUCCESS);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{}\n", version_line(false))
    );
}

#[test]
fn a_failed_write_is_a_wrq_error() {
    assert_eq!(
        run(
            &Command::Version {
                check: false,
                runner: false,
                all: false,
                long: false,
            },
            &mut Broken
        ),
        ExitCode::from(70)
    );
}

#[test]
fn the_queue_commands_take_no_host_and_hold_takes_a_reason() {
    assert_eq!(
        parse(["wrq", "queue", "hold", "--reason", "deploying 3f2a9c1"]).unwrap(),
        Command::Queue {
            command: QueueCommand::Hold {
                reason: Some("deploying 3f2a9c1".into())
            }
        }
    );
    assert_eq!(
        parse(["wrq", "queue", "hold"]).unwrap(),
        Command::Queue {
            command: QueueCommand::Hold { reason: None }
        }
    );
    assert_eq!(
        parse(["wrq", "queue", "release"]).unwrap(),
        Command::Queue {
            command: QueueCommand::Release
        }
    );
    assert_eq!(
        parse(["wrq", "queue", "status"]).unwrap(),
        Command::Queue {
            command: QueueCommand::Status
        }
    );
    parse(["wrq", "queue", "status", "pve"]).unwrap_err();
    parse(["wrq", "queue", "hold", "pve"]).unwrap_err();
    parse(["wrq", "queue"]).unwrap_err();
}

mod forgejo_check {
    use crate::cli::{parse, run, Command, ForgejoCommand};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    const TOKEN: &str = "runner-token-0123";
    const REGISTRATION: &str = "server:\n  connections:\n    forgejo:\n      url: https://git.example/\n      uuid: 11111111-2222-3333-4444-555555555555\n      token: runner-token-0123\n";

    /// A fake Forgejo that answers one request.
    fn fake_forgejo(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let _count = stream.read(&mut request).unwrap();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        format!("http://{address}/api/v1")
    }

    /// A host config whose `[forgejo]` table names secrets in `dir`.
    fn host_config(dir: &Path, api: &str) -> PathBuf {
        let write = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            path
        };
        let token = write("token", "api-token\n");
        let registration = write("registration", REGISTRATION);
        write(
            "host.toml",
            &format!(
                "[cpus]\ngeneral = [0]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n\
                 [forges.forgejo]\nkind = 'forgejo'\napi_url = {api:?}\nscope = \"instance\"\ntoken_file = {token:?}\n\
                 registration_file = {registration:?}\n"
            ),
        )
    }

    fn check(config: &Path) -> (ExitCode, String) {
        let command = parse([
            "wrq",
            "forgejo",
            "check",
            "--config",
            config.to_str().unwrap(),
        ])
        .unwrap()
        .0;
        let mut out = Vec::new();
        let code = run(&command, &mut out);
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn the_check_parses_with_a_default_config_path() {
        assert_eq!(
            parse(["wrq", "forgejo", "check"]).unwrap().0,
            Command::Forgejo {
                command: ForgejoCommand::Check {
                    config: "/etc/wrq/host.toml".into()
                }
            }
        );
    }

    #[test]
    fn the_check_exits_0_on_ok_and_1_on_a_forgejo_error_and_prints_no_token() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let (code, text) = check(&host_config(dir.path(), &fake_forgejo("200 OK", "[]")));
        assert_eq!(code, ExitCode::SUCCESS, "{text}");
        assert!(
            text.contains("ok") && text.contains("https://git.example/"),
            "{text}"
        );
        let rejected = fake_forgejo("401 Unauthorized", r#"{"message":"token is invalid"}"#);
        let (code, text) = check(&host_config(dir.path(), &rejected));
        assert_eq!(code, ExitCode::from(1), "{text}");
        assert!(text.contains("HTTP 401: token is invalid"), "{text}");
        assert!(
            !text.contains(TOKEN) && !text.contains("api-token"),
            "{text}"
        );
    }

    #[test]
    fn a_failing_output_is_a_fault() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let config = host_config(dir.path(), &fake_forgejo("200 OK", "[]"));
        let command = parse([
            "wrq",
            "forgejo",
            "check",
            "--config",
            config.to_str().unwrap(),
        ])
        .unwrap()
        .0;
        assert_ne!(
            run(&command, &mut crate::cli_tests::Broken),
            ExitCode::SUCCESS
        );
    }

    #[test]
    fn a_host_config_without_a_forgejo_table_or_a_file_is_a_fault() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let bare = dir.path().join("bare.toml");
        std::fs::write(
            &bare,
            "[cpus]\ngeneral = [0]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n",
        )
        .unwrap();
        let invalid = dir.path().join("invalid.toml");
        std::fs::write(&invalid, "cpus = [").unwrap();
        for path in [bare, invalid, dir.path().join("missing.toml")] {
            let (code, text) = check(&path);
            assert_ne!(code, ExitCode::SUCCESS);
            assert_eq!(text, "");
        }
    }
}
