use super::{ledger, records, write_jobs, Fixture};
use crate::{
    stats::{self, Window},
    Job,
};
use rusqlite::{
    hooks::{AuthAction, AuthContext, Authorization},
    Connection,
};
use serde::Deserialize;
use std::{collections::BTreeMap, time::Instant};
use wrq_api::types;

const STATS: &str = "/api/v1/stats?window=all";

// The non-optional fields and nested types at 7758854. No nested required fields
// have changed since that revision; keep required-nullable metrics required.
#[derive(Deserialize)]
struct OldStats {
    window: String,
    runs: u64,
    names: Vec<types::StatsName>,
    overview: Vec<types::StatsOverview>,
    sizes: Vec<types::StatsSize>,
    totals: types::StatsTotals,
    choices: types::StatsChoices,
    #[serde(deserialize_with = "super::nullable")]
    metrics: Option<types::StatsMetrics>,
    ci_by_forge: Option<Vec<types::StatsForge>>,
}

fn jobs(count: u64, base: &Job) -> Vec<Job> {
    let mut rows = records(count, base);
    for (n, job) in (0_u64..).zip(&mut rows) {
        if n % 11 == 0 {
            continue;
        }
        let attempt = job.attempt.get_or_insert_with(|| {
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 0, &[]))
        });
        attempt.started_ms = job.submitted_ms + 100 + n % 20;
        attempt.ended_ms = (n % 7 != 0).then_some(attempt.started_ms + 10_000 + n % 10_000);
        job.ended_ms = (n % 2 == 0).then_some(attempt.started_ms + 25_000);
        attempt.memory_limit = if n % 5 == 0 { 64 << 20 } else { 4 << 30 };
        attempt.usage.peak_memory = (8 + n % 32) << 20;
        attempt.usage.peak_cpu_millis = 500 + n % 1_000;
        job.prior_running_ms = n % 23_000;
        job.attempt_number = n % 3;
        job.meter.used_at_ms = n % 3;
        job.meter.cpu_ms = n * 30;
        job.meter.mem_mib_ms = n * 90;
        job.meter.waits.push(crate::meter::Wait {
            from_ms: job.submitted_ms,
            to_ms: attempt.started_ms,
            memory: n % 3 == 0,
        });
        if n % 23 == 0 {
            let mut source = super::super::forgejo_source();
            source.project = "owner/repository".into();
            source.resolved_repository = true;
            job.forgejo = Some(source);
        }
    }
    rows
}

#[test]
fn ended_stats_http_reads_half_backfilled_history_and_decodes_on_old_client() {
    let fixture = Fixture::new();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    fixture.configure(move |coordinator| {
        send.send(jobs(128, &coordinator.state.jobs["job-1"]))
            .unwrap();
    });
    let rows = receive.recv().unwrap();
    let db = ledger(&fixture);
    write_jobs(&db, &rows[..64], true);
    write_jobs(&db, &rows[64..], false);
    db.execute_batch(
        "DELETE FROM ended_job_keys WHERE job_id >= 'history-00096';
         UPDATE ended_job_scan SET after_id='history-00063',last_id='history-00127'",
    )
    .unwrap();
    let (status, value) = fixture.get(STATS);
    assert_eq!(status, 200, "{value}");
    let old: OldStats = serde_json::from_value(value).unwrap();
    let expected = rows
        .iter()
        .filter(|job| job.attempt.is_some() && job.outcome.is_some())
        .count();
    assert_eq!(usize::try_from(old.runs).unwrap(), expected);
}

#[test]
fn ended_stats_preserve_invalid_declaration_failure_outside_window() {
    let fixture = Fixture::new();
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    fixture.configure(move |coordinator| {
        let mut job = jobs(2, &coordinator.state.jobs["job-1"]).pop().unwrap();
        job.job_file = "[unclosed".into();
        send.send(job).unwrap();
    });
    let mut db = ledger(&fixture);
    write_jobs(&db, &[receive.recv().unwrap()], false);
    let path = "/api/v1/stats?window=1h";
    assert_eq!(fixture.get(path).0, 500, "pending row");
    assert_eq!(crate::ended_jobs::backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(fixture.get(path).0, 500, "ready row outside the window");
}

#[test]
fn ended_stats_match_legacy_jobs_field_for_field_first_half() {
    compare_stats_half(0);
}

#[test]
fn ended_stats_match_legacy_jobs_field_for_field_second_half() {
    compare_stats_half(3_500);
}

fn compare_stats_half(offset: usize) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let history: Vec<_> = jobs(
        u64::try_from(offset).unwrap() + 3_500,
        &coordinator.state.jobs["job-1"],
    )
    .into_iter()
    .skip(offset)
    .collect();
    let mut snapshot_cache = crate::jobs::ListViewCache::default();
    let snapshot = snapshot_cache.publish(&mut coordinator.state, "fixture");
    let db = Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    write_jobs(&db, &history, true);
    for job in history {
        coordinator.state.jobs.insert(job.id.clone(), job);
    }
    let window = Window::All;
    let now = 3_610_000;
    let query = BTreeMap::new();
    let start = Instant::now();
    let old = stats::input(&coordinator.state, "fixture", window, now).unwrap();
    let expected = stats::stats(&old, &query, window);
    let legacy = start.elapsed();
    let start = Instant::now();
    let (typed, choices) = stats::read(&db, &snapshot, window, now).unwrap();
    let actual = stats::stats(&typed, &query, window);
    eprintln!(
        "3500 rows from offset {offset}: payloads already in memory {legacy:?}, typed SQLite {:?}",
        start.elapsed()
    );
    assert_eq!(
        serde_json::to_value(choices).unwrap(),
        serde_json::json!({
            "projects": ["repository ci", "test"], "kinds": ["container"], "truncated": false
        })
    );
    assert_eq!(actual, expected);
}

#[test]
fn ended_stats_preserve_model_limits_waits_and_dirty_job_precedence() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let mut rows = jobs(9, &coordinator.state.jobs["job-1"]);
    for (n, job) in (0..).zip(&mut rows) {
        job.name = "model".into();
        job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
        job.host = Some("0".into());
        job.size = Some(wrq_core::Size::Medium);
        if n % 2 == 0 {
            job.admitted = Some(
                serde_json::from_value(serde_json::json!({
                    "cpus": 4, "memory_mib": 4096, "cap_secs": 400
                }))
                .unwrap(),
            );
        }
        if let Some(attempt) = &mut job.attempt {
            let mut level = crate::level_facts_tests::record("level", 2);
            level.resources.memory_peak = Some(1 << 30);
            attempt.level_series.push(level);
        }
    }
    let db = Connection::open(dir.path().join("state.sqlite")).unwrap();
    write_jobs(&db, &rows[..4], true);
    write_jobs(&db, &rows[4..], false);
    // A retained old ended row must not hide the current paused job with that ID.
    for i in [1, 5] {
        let mut dirty = rows[i].clone();
        dirty.phase = wrq_runner::Phase::Paused;
        dirty.meter.waits.clear();
        dirty.outcome = Some(wrq_runner::Outcome::Cancelled);
        coordinator.state.jobs.insert(dirty.id.clone(), dirty);
    }
    let snapshot = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    for job in rows {
        if !coordinator.state.jobs.contains_key(&job.id) {
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    }
    // Commit the remaining projections after Stats reads pending jobs but before
    // it reads the typed rows. The answer and waits must still use the old snapshot.
    let reader = crate::ended_read::open(dir.path()).unwrap();
    let mut writer = Connection::open(dir.path().join("state.sqlite")).unwrap();
    let mut backfilled = false;
    reader
        .authorizer(Some(move |context: AuthContext<'_>| {
            if !backfilled
                && matches!(
                    context.action,
                    AuthAction::Read {
                        table_name: "ended_job_keys",
                        column_name: "stats_end_ms"
                    }
                )
            {
                assert_eq!(crate::ended_jobs::backfill_batch(&mut writer).unwrap(), 5);
                backfilled = true;
            }
            Authorization::Allow
        }))
        .unwrap();
    let now = 80_000;
    let (actual, choices) = stats::read(&reader, &snapshot, Window::All, now).unwrap();
    assert!(crate::ended_read::pending(&db).unwrap().is_empty());
    let expected = stats::input(&coordinator.state, "fixture", Window::All, now).unwrap();
    let query = BTreeMap::new();
    assert_eq!(
        stats::stats(&actual, &query, Window::All),
        stats::stats(&expected, &query, Window::All)
    );
    assert_eq!(
        serde_json::to_value(choices).unwrap()["kinds"],
        serde_json::json!(["container", "tla"])
    );
    let window = Window::Hour;
    let now = 3_610_000;
    let (actual, _) = stats::read(&reader, &snapshot, window, now).unwrap();
    let expected = stats::input(&coordinator.state, "fixture", window, now).unwrap();
    assert_eq!(
        stats::stats(&actual, &query, window),
        stats::stats(&expected, &query, window)
    );
}

#[test]
fn ended_stats_reads_no_payload_over_first_50000_ready_rows() {
    deny_payload_half(1, 50_000);
}

#[test]
fn ended_stats_reads_no_payload_over_second_50000_ready_rows() {
    deny_payload_half(50_001, 100_000);
}

fn deny_payload_half(first: u32, last: u32) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let snapshot = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    let db = Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    db.pragma_update(None, "cache_size", -65_536).unwrap();
    // Each test walks its whole half with `json` denied, rather than sampling rows.
    db.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER,
        false,
    )
    .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    tx.execute(
        "WITH RECURSIVE ids(n) AS (VALUES(?1) UNION ALL SELECT n+1 FROM ids WHERE n<?2)
        INSERT INTO ended_jobs (id,json,kind,name,project,submitted_ms,cursor_ms,stats_end_ms,
            counted_outcome,declared_cpus,declared_memory_bytes,attempt_started_ms,attempt_ended_ms,
            attempt_memory_limit,peak_memory_bytes,peak_cpu_millis,prior_running_ms,first_attempt,
            metered,meter_cpu_ms,meter_mem_mib_ms,projection_sha256)
        SELECT printf('ended-%06d',n),'not a payload','container','gate','wrq',n,n+2000,n+2000,
            'passed',2,134217728,n+1000,n+2000,134217728,1024,500,0,1,0,0,0,zeroblob(32) FROM ids",
        [first, last],
    )
    .unwrap();
    tx.execute(
        "INSERT INTO ended_job_keys SELECT id,cursor_ms,worktree,stats_end_ms,counted_outcome FROM ended_jobs",
        [],
    ).unwrap();
    tx.commit().unwrap();
    let reader = crate::ended_read::open(dir.path()).unwrap();
    reader
        .authorizer(Some(|context: AuthContext<'_>| match context.action {
            AuthAction::Read {
                column_name: "json",
                ..
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    let error = reader.prepare("SELECT json FROM ended_jobs").unwrap_err();
    assert!(error.to_string().contains("prohibited"), "{error}");
    let (input, _) = stats::read(&reader, &snapshot, Window::All, 200_000).unwrap();
    assert_eq!(input.run_count(), 50_000);
}
