use crate::{manager_tests::submission, Manager, Request, SqliteStore, Store};
use std::{fs, path::Path};

const ONE_CPU: &str = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
const TWO_CPUS: &str = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";

/// A coordinator opened on `config`, the file it reloads from.
fn open(dir: &Path, config: &str) -> Manager<SqliteStore> {
    fs::write(dir.join("host.toml"), config).unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        wrq_core::HostConfig::parse(config).unwrap(),
        120_000,
    )
    .unwrap();
    coordinator.config_path = Some(dir.join("host.toml"));
    coordinator
}

fn submit(coordinator: &mut Manager<SqliteStore>, id: &str) {
    let mut request = Request::new("submit");
    let mut declaration = submission();
    declaration.id = id.into();
    request.submission = Some(declaration);
    coordinator.handle(&request, 0).unwrap();
}

fn general_cpus(coordinator: &Manager<SqliteStore>) -> Vec<u32> {
    coordinator
        .state
        .ledger
        .config()
        .home(wrq_core::Side::General)
        .to_vec()
}

#[test]
fn a_reload_gives_the_jobs_admitted_afterwards_the_new_cpu_lists() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    submit(&mut coordinator, "first");
    submit(&mut coordinator, "second");
    let admitted = coordinator.state.ledger.admit_all();
    assert_eq!(admitted.len(), 1, "one CPU runs one job");
    assert_eq!(admitted[0].tests_pool.as_ref().unwrap().ids, [0]);

    fs::write(dir.path().join("host.toml"), TWO_CPUS).unwrap();
    coordinator.handle(&Request::new("reload"), 1).unwrap();

    assert_eq!(general_cpus(&coordinator), [0, 1]);
    let later = coordinator.state.ledger.admit_all();
    assert_eq!(later.len(), 1, "the waiting job takes the new CPU");
    assert_eq!(later[0].tests_pool.as_ref().unwrap().ids, [0, 1]);
    assert_eq!(
        coordinator.state.ledger.running()[0]
            .tests_pool
            .as_ref()
            .unwrap()
            .ids,
        [0],
        "the job that was running keeps its pool cpuset"
    );
}

#[test]
fn a_reload_is_committed_with_the_ledger() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::write(dir.path().join("host.toml"), TWO_CPUS).unwrap();
    coordinator.handle(&Request::new("reload"), 1).unwrap();
    let saved = SqliteStore::open(&dir.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.ledger.config().home(wrq_core::Side::General).to_vec(),
        [0, 1]
    );
}

// r[verify jobs.reload]
#[test]
fn a_file_that_is_not_toml_is_refused_with_its_line_and_the_old_config_stays() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[]\ngeneral=[0\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let error = coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("line 4"), "{error}");
    assert!(error.contains("the running config stays"), "{error}");
    assert_eq!(general_cpus(&coordinator), [0]);
}

// r[verify jobs.reload]
#[test]
fn a_config_that_breaks_a_rule_is_refused_by_name_and_the_old_config_stays() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[0]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let error = coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("CPU 0 is listed more than once"), "{error}");
    assert_eq!(general_cpus(&coordinator), [0]);
}

#[test]
fn an_invalid_cpu_policy_names_the_file_and_job_key() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::write(dir.path().join("host.toml"), "[cpus]\ntla=[]\ngeneral=[0]\n[cpus.jobs]\ngate='invalid'\n[memory]\ntotal='2GiB'\nreserve='1GiB'").unwrap();
    let error = coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("host.toml"), "{error}");
    assert!(error.contains("cpus.jobs.gate"), "{error}");
    assert_eq!(general_cpus(&coordinator), [0]);
}

// r[verify jobs.reload]
#[test]
fn a_missing_file_is_refused_and_the_old_config_stays() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::remove_file(dir.path().join("host.toml")).unwrap();
    let error = coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot read the host config"), "{error}");
    assert_eq!(general_cpus(&coordinator), [0]);
}

#[test]
fn a_service_without_a_host_file_has_nothing_to_reload() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    coordinator.config_path = None;
    let error = coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap_err()
        .to_string();
    assert!(error.contains("no host config file"), "{error}");
}

#[test]
fn unchanged_hangup_does_not_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    coordinator.reload_on_signal();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

#[test]
fn a_hangup_reloads_and_commits_a_good_file_and_ignores_a_bad_one() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path(), ONE_CPU);
    fs::write(dir.path().join("host.toml"), "[cpus\n").unwrap();
    coordinator.reload_on_signal();
    assert_eq!(general_cpus(&coordinator), [0]);

    fs::write(dir.path().join("host.toml"), TWO_CPUS).unwrap();
    coordinator.reload_on_signal();
    assert_eq!(general_cpus(&coordinator), [0, 1]);
    let saved = SqliteStore::open(&dir.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(saved.ledger.config().home(wrq_core::Side::General), [0, 1]);
}

#[test]
fn a_request_flag_is_taken_once() {
    let requested = std::sync::atomic::AtomicBool::new(true);
    let reload = crate::Reload {
        path: "host.toml".into(),
        requested: &requested,
    };
    assert!(reload.take());
    assert!(!reload.take());
}
