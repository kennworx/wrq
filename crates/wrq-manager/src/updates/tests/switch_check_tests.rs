use crate::switch::binary_of;
use crate::switch_check::{check_against, Facts, LEDGER_SCHEMA};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, time::Duration};

const LIMIT: Duration = Duration::from_secs(10);

fn running() -> Facts {
    Facts {
        protocol: 4,
        ledger_schema: 2,
        handover: false,
        working_ledger: false,
        retention_pins: false,
    }
}

/// Place `version` whose binary prints `says` for `version --check` (a script), with a manifest of
/// `protocol` and `ledger_schema`; `manifest_version` is what the manifest calls itself.
fn place(root: &Path, version: &str, manifest_version: &str, facts: &Facts, says: &str) {
    let binary = binary_of(root, version);
    let dir = binary.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::write(&binary, format!("#!/bin/sh\necho '{says}'\n")).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("manifest.toml"),
        format!(
            "version = '{manifest_version}'\nprotocol = {}\nledger_schema = {}\n",
            facts.protocol, facts.ledger_schema
        ),
    )
    .unwrap();
}

fn good(root: &Path, version: &str, facts: &Facts) {
    place(
        root,
        version,
        version,
        facts,
        &serde_json::to_string(facts).unwrap(),
    );
}

fn refusal(root: &Path, version: &str) -> String {
    format!(
        "{:#}",
        check_against(root, version, &running(), LIMIT).unwrap_err()
    )
}

#[test]
fn a_version_whose_manifest_and_binary_agree_is_accepted() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for (protocol, ledger_schema) in [(4, 2), (4, 3)] {
        let facts = Facts {
            protocol,
            ledger_schema,
            ..running()
        };
        good(dir.path(), "1.0.0", &facts);
        check_against(dir.path(), "1.0.0", &running(), LIMIT).unwrap();
    }
}

#[test]
fn complete_version_reply_does_not_wait_for_an_inherited_writer() {
    use std::{io::Write, os::unix::net::UnixStream};

    let (out, mut writer) = UnixStream::pair().unwrap();
    out.set_nonblocking(true).unwrap();
    // Model a concurrent fork still holding the write end after the probed child exited.
    let _inherited = writer.try_clone().unwrap();
    let facts = running();
    writeln!(writer, "{}", serde_json::to_string(&facts).unwrap()).unwrap();
    assert_eq!(
        crate::switch_check::read_facts(out, &writer).unwrap(),
        facts
    );
}

#[test]
fn the_facts_of_this_build_are_what_the_store_migrates_to() {
    use crate::Store;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = crate::SqliteStore::open(&path).unwrap();
    store.save(&crate::store_tests::state()).unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    let schema: u32 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(schema, LEDGER_SCHEMA);
    let facts = Facts::of_this_build();
    assert_eq!(facts.protocol, wrq_core::PROTOCOL_VERSION);
    assert_eq!(facts.ledger_schema, LEDGER_SCHEMA);
}

#[test]
fn known_good_enrollment_requires_the_child_to_advertise_retention_pins() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    place(
        root,
        "1.0.0",
        "1.0.0",
        &running(),
        r#"{"protocol":4,"ledger_schema":2,"handover":true,"working_ledger":true}"#,
    );
    let legacy = crate::launcher_facts(&binary_of(root, "1.0.0")).unwrap();
    let mut pins = crate::FallbackPins::default();
    pins.enroll("1.0.0", &legacy);
    assert!(!pins.contains("1.0.0"));

    let facts = Facts::of_this_build();
    good(root, "2.0.0", &facts);
    let aware = crate::launcher_facts(&binary_of(root, "2.0.0")).unwrap();
    pins.enroll("2.0.0", &aware);
    pins.enroll("3.0.0", &aware);
    pins.enroll("2.0.0", &aware);
    pins.enroll("4.0.0", &aware);
    pins.enroll("1.0.0", &legacy);
    assert_eq!(pins.versions(), ["4.0.0", "2.0.0"]);
}

#[test]
fn live_switch_requires_pin_support_when_history_cannot_prove_no_pins() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let version = "2.0.0";
    let mut facts = Facts::of_this_build();
    facts.retention_pins = false;
    good(root, version, &facts);
    crate::switch_check::check(root, version).unwrap();
    let mut history = crate::FallbackHistory::default();
    history.good.enroll("1.0.0", &crate::Facts::of_this_build());
    history.save(root).unwrap();
    for corrupt in [false, true] {
        if corrupt {
            rusqlite::Connection::open(root.join(crate::STARTUP_FALLBACK_FILE))
                .unwrap()
                .execute("DROP TABLE pins", [])
                .unwrap();
        }
        let error = crate::switch_check::check(root, version).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot honor known-good build pins"),
            "{error:#}"
        );
    }
    facts.retention_pins = true;
    good(root, version, &facts);
    crate::switch_check::check(root, version).unwrap();
}

#[test]
fn a_version_without_a_manifest_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    good(dir.path(), "1.0.0", &running());
    fs::remove_file(dir.path().join("versions/1.0.0/manifest.toml")).unwrap();
    assert!(refusal(dir.path(), "1.0.0").contains("manifest.toml"));
    fs::write(
        dir.path().join("versions/1.0.0/manifest.toml"),
        "version = ",
    )
    .unwrap();
    assert!(refusal(dir.path(), "1.0.0").contains("manifest.toml"));
}

#[test]
fn an_escaping_manifest_is_refused_before_parsing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    good(dir.path(), "1.0.0", &running());
    let manifest = dir.path().join("versions/1.0.0/manifest.toml");
    fs::remove_file(&manifest).unwrap();
    fs::write(dir.path().join("outside"), "invalid TOML").unwrap();
    std::os::unix::fs::symlink("../../outside", manifest).unwrap();
    assert!(refusal(dir.path(), "1.0.0").contains("manifest.toml resolves outside"));
}

#[test]
fn a_manifest_naming_another_version_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    place(dir.path(), "1.0.0", "2.0.0", &running(), "{}");
    let message = refusal(dir.path(), "1.0.0");
    assert!(message.contains("names version 2.0.0"), "{message}");
}

#[test]
fn a_protocol_that_cannot_serve_the_current_clients_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for protocol in [2, 3, 6] {
        let facts = Facts {
            protocol,
            ..running()
        };
        good(dir.path(), "1.0.0", &facts);
        let message = refusal(dir.path(), "1.0.0");
        assert!(
            message.contains(&format!("protocol {protocol}")),
            "{message}"
        );
    }
}

#[test]
fn a_ledger_schema_older_than_the_ledger_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    good(
        dir.path(),
        "1.0.0",
        &Facts {
            ledger_schema: 1,
            ..running()
        },
    );
    let message = refusal(dir.path(), "1.0.0");
    assert!(message.contains("ledger schema 1"), "{message}");
    assert!(message.contains("which is at 2"), "{message}");
}

#[test]
fn a_binary_that_reports_other_facts_than_its_manifest_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    place(
        dir.path(),
        "1.0.0",
        "1.0.0",
        &running(),
        r#"{"protocol":4,"ledger_schema":9}"#,
    );
    let message = refusal(dir.path(), "1.0.0");
    assert!(message.contains("reports"), "{message}");
}

#[test]
fn a_binary_that_does_not_run_or_does_not_answer_is_refused() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    good(dir.path(), "1.0.0", &running());
    let binary = binary_of(dir.path(), "1.0.0");

    fs::write(&binary, "not a program").unwrap();
    assert!(refusal(dir.path(), "1.0.0").contains("cannot run"));

    fs::write(&binary, "#!/bin/sh\necho nonsense\n").unwrap();
    assert!(refusal(dir.path(), "1.0.0").contains("does not report"));

    fs::write(&binary, "#!/bin/sh\nexec sleep 30\n").unwrap();
    let message = format!(
        "{:#}",
        check_against(dir.path(), "1.0.0", &running(), Duration::from_millis(300)).unwrap_err()
    );
    assert!(message.contains("did not answer"), "{message}");
}
