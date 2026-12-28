use super::{ledger, nullable, persist, seed, Fixture};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const PAGE: &str = "/api/v1/jobs";
const PAGE_NOW: u64 = 10_000;

// Required wire fields of PageJobRecord at 7758854. Its optional fields (including
// model and truncation fields) are compared independently by full JSON equality.
#[derive(Deserialize, Serialize)]
struct OldPageRow {
    id: String,
    name: String,
    kind: String,
    state: String,
    #[serde(deserialize_with = "nullable")]
    hold: Option<String>,
    pause_requested: bool,
    #[serde(deserialize_with = "nullable")]
    stopping_s: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    pause: Option<wrq_api::types::Pause>,
    #[serde(deserialize_with = "nullable")]
    outcome: Option<String>,
    priority: i32,
    source: wrq_api::types::Source,
    #[serde(deserialize_with = "nullable")]
    forgejo: Option<wrq_api::types::ForgejoViewSource>,
    #[serde(deserialize_with = "nullable")]
    host: Option<String>,
    cpus: u32,
    cpu_ids: Vec<u32>,
    #[serde(deserialize_with = "nullable")]
    pool_size: Option<u32>,
    mem_gib: f64,
    #[serde(deserialize_with = "nullable")]
    memory_note: Option<String>,
    queued_s_ago: u64,
    elapsed_s: u64,
    #[serde(deserialize_with = "nullable")]
    cap_s: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    position: Option<u64>,
    lines: u64,
    live: bool,
    #[serde(deserialize_with = "nullable")]
    container_count: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    exit_code: Option<i32>,
    #[serde(deserialize_with = "nullable")]
    expected: Option<String>,
    #[serde(deserialize_with = "nullable")]
    note: Option<String>,
    submitted_ms: u64,
    #[serde(deserialize_with = "nullable")]
    ended_ms: Option<u64>,
}

fn page(fixture: &Fixture, path: &str) -> (Option<String>, Vec<Value>) {
    let (status, headers, body) = fixture.raw("GET", path);
    assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
    let next = headers.into_iter().find_map(|(key, value)| {
        key.eq_ignore_ascii_case("X-Wrq-Next-Before")
            .then_some(value)
    });
    let rows: Vec<Value> = serde_json::from_slice(&body).unwrap();
    for row in &rows {
        let submitted = row["submitted_ms"].as_u64().unwrap();
        let age = PAGE_NOW.saturating_sub(submitted) / 1000;
        assert_eq!(row["queued_s_ago"], age);
        if row["state"] == "ended" {
            assert!(row.get("original_selection").is_none());
        }
    }
    (next, rows)
}

fn pages(
    fixture: &Fixture,
    mut before: Option<String>,
    mut count: usize,
) -> Vec<(Option<String>, Vec<Value>)> {
    let mut pages = Vec::new();
    while count > 0 {
        let mut path = format!("{PAGE}?limit={count}");
        if let Some(id) = &before {
            use std::fmt::Write as _;
            write!(path, "&before={id}").unwrap();
        }
        let (next, rows) = page(fixture, &path);
        assert!(!rows.is_empty() && rows.len() <= count, "{path}");
        count -= rows.len();
        assert!(count == 0 || next.is_some(), "premature end: {path}");
        before.clone_from(&next);
        pages.push((next, rows));
    }
    pages
}

fn compare_legacy_pages(start: usize, end: usize) {
    use std::cmp::Reverse;
    use wrq_runner::Phase;

    let mut jobs = Vec::new();
    // Keep the legacy comparison's starting cursor and one lookahead row.
    // The typed requests still read the full 7,000-job ledger in each test.
    let fixture = Fixture::with_state(|coordinator| {
        jobs = super::records(7_000, &coordinator.state.jobs["job-1"]);
        jobs.sort_unstable_by(|left, right| {
            let time = |job: &crate::Job| Reverse(job.ended_ms.unwrap_or(job.submitted_ms));
            time(left)
                .cmp(&time(right))
                .then_with(|| left.id.cmp(&right.id))
        });
        for job in jobs
            .iter()
            .take(end + 1)
            .skip(start.saturating_sub(1))
            .cloned()
        {
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    fixture.set_page_now(PAGE_NOW);
    let before = start.checked_sub(1).map(|index| jobs[index].id.clone());
    let count = end - start + usize::from(start == 0); // Include the active job on page one.
    let legacy = pages(&fixture, before.clone(), count);
    // A nonfinal slice must hand off to the exact cursor used by the next slice.
    let next = (end < jobs.len()).then(|| jobs[end - 1].id.as_str());
    assert_eq!(legacy.last().unwrap().0.as_deref(), next);

    fixture.configure(|coordinator| {
        coordinator
            .state
            .jobs
            .retain(|_, job| job.phase != Phase::Ended)
    });
    super::write_jobs(&ledger(&fixture), &jobs, true);
    let typed = pages(&fixture, before, count);
    assert_eq!(typed.len(), legacy.len());
    for (left, right) in typed.into_iter().zip(legacy) {
        assert_eq!(left.0, right.0);
        assert_eq!(left.1.len(), right.1.len());
        for (actual, expected) in left.1.into_iter().zip(right.1) {
            assert_eq!(actual, expected);
        }
    }
}

// The two 3,500-row comparisons each took nearly 6 s in an instrumented gate.
// Keep the full typed ledger but build and traverse fewer legacy views per test.
#[test]
fn ended_page_list_matches_first_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_legacy_pages(0, 1_750);
}

#[test]
fn ended_page_list_matches_second_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_legacy_pages(1_750, 3_500);
}

#[test]
fn ended_page_list_matches_third_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_legacy_pages(3_500, 5_250);
}

#[test]
fn ended_page_list_matches_fourth_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_legacy_pages(5_250, 7_000);
}

#[test]
fn ended_page_list_merges_half_backfilled_rows_with_filters() {
    let fixture = seed(128);
    fixture.configure(|coordinator| {
        coordinator.state.ledger.reload(crate::forgejo_ci_tests::host("https://forge.invalid", "token", "config"));
        let job = coordinator.state.jobs.get_mut("history-00000").unwrap();
        job.platforms = Some(vec!["linux/amd64".into()]);
        job.cpu_ids = vec![3, 1];
        job.lease_expired = true;
        job.manager_note = Some("x".repeat(600));
        let attempt = job.attempt.as_mut().unwrap();
        attempt.diagnostics = vec!["supervisor failure: failed".into(), "hidden diagnostic".into()];
        attempt.log_lines = Some(19);
        attempt.usage.container_count = Some(2);
        attempt.overload_freeze = Some(wrq_runner::FreezeTime { total_ms: 42, ..Default::default() });
        job.ci = Some(serde_json::from_value(serde_json::json!({
            "repository":"org/repo","image":"runner","command":[],"working_dir":"/work",
            "config_file":"config","registration_file":"registration","registration_secret":"fixture",
            "mounts":[],"cpus":1,"memory_mib":64,"priority":1,
            "timeout":{"secs":60,"nanos":0},"ci_cap_secs":50,"memory":"64MiB"
        })).unwrap());
        let mut legacy_ci = job.ci.clone().unwrap();
        legacy_ci.registration_secret = None;
        let attempt = job.attempt.clone();
        let legacy_job = coordinator.state.jobs.get_mut("history-00001").unwrap();
        legacy_job.ci = Some(legacy_ci);
        legacy_job.attempt = attempt;
    });
    let paths = [
        PAGE,
        "/api/v1/jobs?all=1",
        "/api/v1/jobs?outcome=passed&kind=container&project=test&worktree=%2Fa&limit=3",
        "/api/v1/jobs?before=history-00000&limit=3",
        "/api/v1/jobs?worktree=%2Falias",
    ];
    fixture.set_page_now(PAGE_NOW);
    let expected = paths.map(|path| page(&fixture, path));
    let rows = &expected[1].1;
    for id in ["history-00000", "history-00001"] {
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        assert!(row["note"]
            .as_str()
            .unwrap()
            .contains("CI load freeze limited to"));
    }
    persist(&fixture, 128, false);
    let mut db = ledger(&fixture);
    db.execute_batch(
        "DELETE FROM ended_job_keys WHERE job_id>='history-00064';
        UPDATE ended_job_scan SET after_id='history-00063',last_id='history-00127'",
    )
    .unwrap();
    assert_eq!(crate::ended_jobs::backfill_batch(&mut db).unwrap(), 64);
    for (path, expected) in paths.into_iter().zip(expected) {
        assert_eq!(page(&fixture, path), expected, "{path}");
        let (_, _, raw) = fixture.raw("GET", path);
        let _: Vec<OldPageRow> = serde_json::from_slice(&raw).unwrap();
    }
    assert_eq!(
        fixture
            .get("/api/v1/jobs?outcome=passed&before=history-00000")
            .0,
        400
    );
}

#[test]
fn ended_page_list_keeps_model_figures_and_attempt_end_fallback() {
    let (fixture, id) = super::super::model_fixture(false);
    fixture.configure(move |coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        let model = coordinator.state.jobs.get_mut(&id).unwrap();
        model.phase = wrq_runner::Phase::Ended;
        model.host = Some("0".into());
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&id, 1, &[]));
        attempt.ended_ms = Some(3_000);
        model.attempt = Some(attempt);
        let mut admitted = model.clone();
        admitted.id = "admitted-model".into();
        admitted.admitted = Some(
            serde_json::from_value(serde_json::json!({"cpus":4,"memory_mib":4096,"cap_secs":400}))
                .unwrap(),
        );
        coordinator.state.jobs.insert(admitted.id.clone(), admitted);
    });
    fixture.set_page_now(PAGE_NOW);
    let expected = page(&fixture, PAGE);
    assert_eq!(expected.1.len(), 3);
    persist(&fixture, 2, false);
    assert_eq!(
        crate::ended_jobs::backfill_batch(&mut ledger(&fixture)).unwrap(),
        2
    );
    assert_eq!(page(&fixture, PAGE), expected);
}

#[test]
fn ended_page_list_reads_zero_payload_bytes_over_100000_ready_rows() {
    use rusqlite::{
        hooks::{AuthAction, AuthContext, Authorization},
        Connection,
    };

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let db = Connection::open(root.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    db.execute_batch("BEGIN;
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<100000)
        INSERT INTO ended_jobs (id,json,name,project,worktree,kind,outcome,submitted_ms,cursor_ms,
            held,pause_requested,has_platforms,lease_expired,is_ci,declared_cpus,declared_memory_bytes,attempt_number)
        SELECT printf('ended-%06d',n),'not a payload','gate','wrq','/tree','container','passed',n,n,
            NULL,0,0,0,0,1,134217728,0 FROM ids;
        UPDATE ended_jobs SET projection_sha256=zeroblob(32); COMMIT;").unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ended_job_keys WHERE cursor_ms IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        100_000
    );
    let reader = crate::ended_read::open(root.path()).unwrap();
    reader
        .authorizer(Some(|context: AuthContext<'_>| match context.action {
            AuthAction::Read {
                column_name: "json",
                ..
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    let _denied = reader
        .prepare("SELECT json FROM ended_jobs LIMIT 1")
        .unwrap_err();
    let mut server = crate::http::HttpServer::bind_shared(
        "127.0.0.1:0",
        root.path(),
        "fixture",
        crate::http::ListSnapshots::shared("fixture"),
    )
    .unwrap();
    server.publish_list_snapshot(&mut coordinator);
    let context = server.client_list_context();
    let snapshot = context.host_snapshot.load_full().unwrap();
    let read_snapshot = crate::storage::SqliteEndedJobSnapshot::from_connection(reader).unwrap();
    let (rows, next, _) = crate::http::page_jobs_in_snapshot(
        &context,
        &snapshot,
        &read_snapshot,
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 101);
    assert_eq!(rows[1]["id"], "ended-100000");
    assert_eq!(next.as_deref(), Some("ended-099901"));
}
