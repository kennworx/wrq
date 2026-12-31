use crate::image_retention::{
    observe_configured, observe_start, observe_version, versions, Schedule,
};
use wrq_core::UnixMillis;

fn config(keep: usize, names: &[String]) -> wrq_runner::RunnerConfig {
    wrq_runner::RunnerConfig {
        image_names: names.to_vec(),
        image_keep_versions: keep,
        ..Default::default()
    }
}

fn run(root: &std::path::Path, version: &str, keep: usize, names: &[String], now: u64) {
    crate::image_retention::run_when_safe(root, version, &config(keep, names), now, true);
}

#[test]
fn the_newest_versions_include_unusable_records_and_unrecorded_directories() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir_all(root.path().join("versions/1.0.0")).unwrap();
    std::fs::create_dir_all(root.path().join("versions/not-a-version")).unwrap();
    std::fs::write(root.path().join("versions/2.0.0.json"), "invalid").unwrap();
    assert_eq!(
        versions(root.path(), "3.0.0", 4).unwrap(),
        ["3.0.0", "2.0.0", "1.0.0"]
    );
    assert_eq!(
        versions(root.path(), "1.0.0", 2).unwrap(),
        ["1.0.0", "2.0.0"]
    );
}

#[test]
fn a_missing_record_among_the_kept_versions_skips_the_whole_prune() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir_all(root.path().join("versions/1.0.0")).unwrap();
    let id = format!("sha256:{}", "a".repeat(64));
    let expected = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"];
    let needed = serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id});
    std::fs::write(root.path().join("versions/2.0.0.json"), serde_json::json!({"format":2,"expected":expected,"version":"2.0.0","recorded_at":1,"needed":needed}).to_string()).unwrap();
    let before = fake.calls();
    run(
        root.path(),
        "2.0.0",
        2,
        &["wrq-job:current".into()],
        86_400_000,
    );
    assert_eq!(fake.calls(), before);
    let saved = std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap();
    run(
        root.path(),
        "2.0.0",
        2,
        &["wrq-job:current".into()],
        86_400_001,
    );
    assert_eq!(
        std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap(),
        saved
    );
}

#[test]
fn the_daily_schedule_survives_restart_and_only_runs_when_due() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let id = format!("sha256:{}", "a".repeat(64));
    let image = "1.0.0-1234567";
    let deploy = "1.0.0-abcdef1-20261216T000010Z";
    let legacy = "1.0.0-9";
    for version in [image, deploy, legacy] {
        let expected = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"];
        let needed = serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id});
        std::fs::write(root.path().join(format!("versions/{version}.json")), serde_json::json!({"format":2,"expected":expected,"version":version,"recorded_at":1,"needed":needed}).to_string()).unwrap();
    }
    let staged = root.path().join("versions/1.0.0-abcdef1-20261216T000011Z");
    std::fs::create_dir(&staged).unwrap();
    std::fs::write(staged.join("failed"), "staged: not yet applied\n").unwrap();
    let names = vec!["wrq-job:current".into()];
    run(root.path(), image, 2, &names, 86_400_000);
    let first = fake.calls();
    assert!(
        !first.is_empty(),
        "complete image records must allow pruning"
    );
    assert_eq!(
        versions(root.path(), deploy, 3).unwrap(),
        [deploy, legacy, image]
    );
    run(root.path(), deploy, 3, &names, 86_400_001);
    assert_eq!(fake.calls(), first);
    run(root.path(), deploy, 3, &names, 172_800_000);
    assert!(fake.calls().len() > first.len());
    assert!(staged.is_dir());
}

#[test]
fn build_pruning_follows_the_image_decision_and_its_daily_schedule() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for name in ["1.0.0", "2.0.0"] {
        let path = root.path().join("versions").join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("wrq"), "binary").unwrap();
        std::fs::write(path.join("manifest.toml"), format!("version = '{name}'\n")).unwrap();
    }
    std::env::set_var(crate::version_inventory::LAUNCHER_VERSION, "2.0.0");
    let names = vec!["wrq-job:current".into()];
    run(root.path(), "2.0.0", 1, &names, 86_400_000);
    assert!(!root.path().join("versions/1.0.0").exists());
    let old = root.path().join("versions/1.0.0");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("wrq"), "binary").unwrap();
    std::fs::write(old.join("manifest.toml"), "version = '1.0.0'\n").unwrap();
    run(root.path(), "2.0.0", 1, &names, 86_400_001);
    assert!(old.exists());
    std::env::remove_var(crate::version_inventory::LAUNCHER_VERSION);
}

#[test]
fn an_unconfigured_or_not_yet_ready_runner_does_not_start_retention() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    run(root.path(), "1.0.0", 2, &[], 86_400_000);
    crate::image_retention::run_when_safe(
        root.path(),
        "1.0.0",
        &config(2, &["wrq-job:current".into()]),
        86_400_000,
        false,
    );
    assert!(!root.path().join("versions").exists());
}

#[test]
fn only_a_configured_runner_records_its_version() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    observe_configured(root.path(), "1.0.0", &[]).unwrap();
    assert!(!root.path().join("versions").exists());
    observe_configured(root.path(), "1.0.0", &["wrq-job:current".into()]).unwrap();
    assert!(root.path().join("versions/image-prune-schedule").is_file());
}

#[test]
fn an_existing_schedule_without_pending_tracks_the_next_switch() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let path = root.path().join("versions/image-prune-schedule");
    std::fs::write(&path, r#"{"version":"1.0.0","last_ms":123}"#).unwrap();
    observe_start(root.path(), "2.0.0", None).unwrap();
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(state["last_ms"], 123);
    assert_eq!(state["pending"], serde_json::json!(["2.0.0"]));
}

#[test]
fn unreadable_schedule_or_failed_persistence_refuses_start() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let schedule = root.path().join("versions/image-prune-schedule");
    std::fs::write(&schedule, "invalid").unwrap();
    assert!(observe_start(root.path(), "1.0.0", None).is_err());
    std::fs::remove_file(&schedule).unwrap();
    std::fs::create_dir(&schedule).unwrap();
    assert!(observe_start(root.path(), "1.0.0", None).is_err());
    std::fs::remove_dir(&schedule).unwrap();
    std::fs::create_dir(root.path().join("versions/image-prune-schedule.new")).unwrap();
    assert!(observe_start(root.path(), "1.0.0", None).is_err());
}

#[test]
fn a_skipped_pass_keeps_the_pending_switch() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    observe_start(root.path(), "2.0.0", Some("1.0.0")).unwrap();
    run(
        root.path(),
        "2.0.0",
        1,
        &["wrq-job:current".into()],
        86_400_000,
    );
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["pending"], serde_json::json!(["2.0.0"]));
}

#[test]
fn a_first_switch_without_schedule_keeps_the_pending_pass() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    observe_start(root.path(), "2.0.0", Some("1.0.0")).unwrap();
    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["pending"], serde_json::json!(["2.0.0"]));
    observe_start(root.path(), "2.0.0", Some("1.0.0")).unwrap();
    let again: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap(),
    )
    .unwrap();
    assert_eq!(again["pending"], serde_json::json!(["2.0.0"]));
    let fresh = tempfile::tempdir_in("../../tmp").unwrap();
    observe_start(fresh.path(), "1.0.0", Some("1.0.0")).unwrap();
    assert!(fresh.path().join("versions/image-prune-schedule").is_file());
}

#[test]
fn pending_switches_survive_restart_until_each_daily_pass() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("versions")).unwrap();
    let id = format!("sha256:{}", "a".repeat(64));
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        let expected = ["wrq-job:current", "wrq-tla:1", "wrq-quint:1"];
        let needed = serde_json::json!({"wrq-job:current": id, "wrq-tla:1": id, "wrq-quint:1": id, "wrq-launcher": id});
        std::fs::write(root.path().join(format!("versions/{version}.json")), serde_json::json!({"format":2,"expected":expected,"version":version,"recorded_at":1,"needed":needed}).to_string()).unwrap();
    }
    let names = vec!["wrq-job:current".into()];
    observe_version(root.path(), "1.0.0").unwrap();
    run(root.path(), "1.0.0", 1, &names, 86_400_000);
    let first = fake.calls();
    observe_version(root.path(), "2.0.0").unwrap();
    observe_version(root.path(), "3.0.0").unwrap();
    observe_version(root.path(), "3.0.0").unwrap();
    let state = || -> serde_json::Value {
        serde_json::from_slice(
            &std::fs::read(root.path().join("versions/image-prune-schedule")).unwrap(),
        )
        .unwrap()
    };
    assert_eq!(state()["pending"], serde_json::json!(["2.0.0", "3.0.0"]));
    run(root.path(), "3.0.0", 1, &names, 86_400_001);
    assert_eq!(fake.calls(), first);
    run(root.path(), "3.0.0", 1, &names, 172_800_000);
    assert_eq!(state()["pending"], serde_json::json!(["3.0.0"]));
    let second = fake.calls();
    assert!(second.len() > first.len());
    run(root.path(), "3.0.0", 1, &names, 259_200_000);
    assert_eq!(state()["pending"], serde_json::json!([]));
    assert!(fake.calls().len() > second.len());
}

#[test]
fn the_prune_runs_once_after_a_switch_and_at_most_daily() {
    let mut schedule = Schedule {
        version: "1.0.0".into(),
        last_ms: UnixMillis::default(),
        pending: Vec::new(),
    };
    let at = UnixMillis::from_millis;
    let day = 86_400_000;
    assert!(schedule.due(at(day)));
    schedule.last_ms = at(day);
    assert!(!schedule.due(at(day - 1)));
    assert!(!schedule.due(at(day + 1)));
    assert!(!schedule.due(at(2 * day - 1)));
    assert!(schedule.due(at(2 * day)));
    schedule.last_ms = at(2 * day);
    assert!(!schedule.due(at(2 * day + 1)));
    assert!(schedule.due(at(3 * day)));
    schedule.last_ms = at(u64::MAX - 1);
    assert!(!schedule.due(at(u64::MAX)));
}
