//! A running TLA job's line against the earlier runs of its configuration in the history.
use crate::progress_tests::{call, coordinator, running_tla};
use crate::{Coordinator, RunEntry, SqliteStore, Store};
use wrq_runner::{HistoryEstimate, LevelRecord, NoHistoryEstimate};

/// The running job's id, with the key and hashes its earlier runs must share.
pub(crate) fn running(coordinator: &mut Coordinator<SqliteStore>) -> (String, RunEntry) {
    running_tla(coordinator);
    let (id, job) = coordinator.state.jobs.iter().next().unwrap();
    let mut entry = crate::store_tests::run("template", "Spec.cfg", 100);
    entry.key = crate::RunKey {
        project: job.source.project.clone(),
        job: job.name.clone(),
        configuration: job.tla.as_ref().unwrap().configuration.clone(),
    };
    entry.spec_hash.clone_from(&job.run.spec_hash);
    entry.config_hash.clone_from(&job.run.config_hash);
    assert!(entry.spec_hash.is_some() && entry.config_hash.is_some());
    (id.clone(), entry)
}

/// Levels 1 to `depth`, one every `step_ms`.
pub(crate) fn levels(depth: u64, step_ms: u64) -> Vec<LevelRecord> {
    (1..=depth)
        .map(|at| {
            let mut record = crate::store_tests::level(at);
            record.running_ms = at * step_ms;
            record
        })
        .collect()
}

/// Record `entry` as a run `name` that ended at `ended_ms` and took `running_ms`.
pub(crate) fn record(
    coordinator: &mut Coordinator<SqliteStore>,
    template: &RunEntry,
    name: &str,
    ended_ms: u64,
    running_ms: u64,
    series: &[LevelRecord],
) {
    let mut entry = template.clone();
    entry.run = name.into();
    entry.ended_ms = ended_ms;
    entry.started_ms = ended_ms - 1;
    entry.running_ms = running_ms;
    coordinator.store.record_run(&entry, series).unwrap();
}

fn line(coordinator: &mut Coordinator<SqliteStore>, id: &str) -> String {
    call(coordinator, "wait", Some(id)).progress
}

#[test]
fn the_line_compares_with_earlier_runs_and_estimates_from_them() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    let (id, template) = running(&mut coordinator);
    // This run is at level 12 after 240 s. The newer run was there after 120 s and took 200 s
    // in all; the older one after 96 s and took 176 s.
    record(
        &mut coordinator,
        &template,
        "new",
        200,
        200_000,
        &levels(20, 10_000),
    );
    record(&mut coordinator, &template, "old", 100, 176_000, &{
        let mut series = levels(20, 8_000);
        series[19].running_ms = 176_000;
        series
    });

    assert_eq!(
        line(&mut coordinator, &id),
        "running, elapsed 90s; 12.4M distinct states, level 12, 4m00s (prev 2m00s, +100%), \
         est 3m ±20s from 2 runs"
    );
    let status = call(&mut coordinator, "status", None);
    let progress = status.jobs[0].progress.clone().unwrap();
    assert!(progress.describe().unwrap().starts_with(
        "12.4M distinct states, level 12, 4m00s (prev 2m00s, +100%), est 3m ±20s from 2 runs"
    ));
    // `--json` carries the full comparison.
    let json = serde_json::to_value(&status.jobs[0]).unwrap();
    let comparison = &json["progress"]["comparison"];
    assert_eq!(comparison["depth"], 12);
    assert_eq!(comparison["previous"]["percent"], 100);
    assert_eq!(comparison["estimate"]["runs"], 2);
    assert_eq!(comparison["estimate"]["eta_ms"]["mid"], 180_000);
}

#[test]
fn runs_that_do_not_count_are_left_out() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    let (id, template) = running(&mut coordinator);
    let series = levels(20, 10_000);
    let own = {
        let job = &coordinator.state.jobs[&id];
        job.attempt_id()
    };
    let mut partial = template.clone();
    partial.complete = false;
    let mut changed_spec = template.clone();
    changed_spec.spec_hash = Some("another".into());
    let mut changed_config = template.clone();
    changed_config.config_hash = Some("another".into());
    let mut other_key = template.clone();
    other_key.key.configuration = "Other.cfg".into();
    for (name, entry) in [
        (own.as_str(), &template),
        ("partial", &partial),
        ("spec", &changed_spec),
        ("config", &changed_config),
        ("other", &other_key),
    ] {
        record(&mut coordinator, entry, name, 100, 200_000, &series);
    }
    assert_eq!(
        line(&mut coordinator, &id),
        "running, elapsed 90s; 12.4M distinct states, \
         no estimate: no comparable complete run to estimate from"
    );
    let status = call(&mut coordinator, "status", None);
    let comparison = status.jobs[0]
        .progress
        .as_ref()
        .unwrap()
        .comparison
        .unwrap();
    assert_eq!(comparison.previous, None);
    assert_eq!(
        comparison.estimate,
        HistoryEstimate::Withheld {
            reason: NoHistoryEstimate::NoComparableRun
        }
    );
}

#[test]
fn only_the_newest_runs_are_read_and_a_run_without_a_series_is_skipped() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    let (id, template) = running(&mut coordinator);
    for at in 1..=8 {
        let name = format!("run{at}");
        record(
            &mut coordinator,
            &template,
            &name,
            at * 100,
            200_000,
            &levels(20, 10_000),
        );
    }
    let comparison = |coordinator: &mut Coordinator<SqliteStore>| {
        let status = call(coordinator, "status", None);
        status.jobs[0]
            .progress
            .as_ref()
            .unwrap()
            .comparison
            .unwrap()
    };
    let HistoryEstimate::Eta(from) = comparison(&mut coordinator).estimate else {
        panic!("expected an estimate")
    };
    assert_eq!(from.runs, 5, "the newest five of eight");

    // The disk cap evicted the series of the newest runs: the older ones take their place, and
    // with fewer than five left the line rests on those.
    let evicted: Vec<String> = (3..=8).map(|at| format!("run{at}")).collect();
    coordinator.store.drop_series(&evicted).unwrap();
    let HistoryEstimate::Eta(from) = comparison(&mut coordinator).estimate else {
        panic!("expected an estimate")
    };
    assert_eq!(from.runs, 2);
    assert!(line(&mut coordinator, &id).ends_with("est 3m ±0s from 2 runs"));
}

#[test]
fn a_job_that_is_not_a_running_tla_check_has_no_comparison() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    let (id, _) = running(&mut coordinator);
    coordinator.state.jobs.get_mut(&id).unwrap().attempt = None;
    let status = call(&mut coordinator, "status", None);
    let progress = status.jobs[0].progress.as_ref().unwrap();
    assert_eq!(progress.comparison, None);
    assert_eq!(progress.tla, None);
}

#[test]
fn a_progress_from_an_older_coordinator_keeps_the_single_run_estimate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = coordinator(&dir);
    let (_, _) = running(&mut coordinator);
    let status = call(&mut coordinator, "status", None);
    let mut progress = status.jobs[0].progress.clone().unwrap();
    progress.comparison = None;
    assert!(progress
        .describe()
        .unwrap()
        .starts_with("12.4M distinct states, eta 3m"));
    let mut json = serde_json::to_value(&progress).unwrap();
    assert!(json.as_object_mut().unwrap().remove("comparison").is_none());
    let read: crate::Progress = serde_json::from_value(json).unwrap();
    assert_eq!(read.comparison, None);
}
