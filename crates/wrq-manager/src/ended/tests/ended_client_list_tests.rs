use super::Fixture;
use crate::{ended_client_list, ended_jobs, ended_list, ended_read, Job, Request};
use rusqlite::{params, Connection};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::time::Instant;
use wrq_api::types;
use wrq_runner::{Outcome, Phase};

#[path = "ended_exec_list_tests.rs"]
mod ended_exec_list_tests;
#[path = "ended_page_list_tests.rs"]
mod ended_page_list_tests;
#[path = "ended_stats_tests.rs"]
mod ended_stats_tests;

const CLIENT: &str = "/api/v1/client/ls";
const PAGE_SIZE: usize = 200;

// Client list job shape at runner revision 7758854. The shared leaf types had no
// required-field changes since that revision. Required nullable fields must be present.
#[derive(Deserialize, Serialize)]
struct OldJob {
    id: String,
    name: String,
    source: types::Source,
    #[serde(deserialize_with = "nullable")]
    forgejo: Option<types::ClientForgejoSource>,
    phase: String,
    #[serde(deserialize_with = "nullable")]
    outcome: Option<types::RunOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_tree_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    written_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log_bytes: Option<u64>,
    submitted_ms: u64,
    #[serde(deserialize_with = "nullable")]
    ended_ms: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    host: Option<String>,
    #[serde(deserialize_with = "nullable")]
    host_state: Option<String>,
    #[serde(deserialize_with = "nullable")]
    admitted: Option<types::ClientAdmitted>,
    privileged_services: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    attempt: Option<types::ClientAttemptSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempts: Option<Vec<types::AttemptEnd>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt_lines: Option<u64>,
    #[serde(deserialize_with = "nullable")]
    priority: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    main_service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image_build_warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    manager_note: Option<String>,
    #[serde(deserialize_with = "nullable")]
    held: Option<String>,
    frozen: bool,
    pause_requested: bool,
    #[serde(deserialize_with = "nullable")]
    progress: Option<types::ClientProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<Vec<types::ClientWaiting>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_truncated: Option<bool>,
    contact: types::ClientContact,
    #[serde(deserialize_with = "nullable")]
    grace_left_secs: Option<u64>,
}

fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

fn records(count: u64, template: &Job) -> Vec<Job> {
    (0..count)
        .map(|n| {
            let mut job = template.clone();
            job.id = format!("history-{n:05}");
            job.phase = Phase::Ended;
            job.submitted_ms = 10 + n % 97 / 3;
            job.ended_ms = (!n.is_multiple_of(2)).then_some(job.submitted_ms + 1);
            job.outcome = match n % 9 {
                0 => None,
                1 => Some(Outcome::Passed),
                2 => Some(Outcome::Unexpected),
                3 => Some(Outcome::Failed(19)),
                4 => Some(Outcome::Oom),
                5 => Some(Outcome::Timeout),
                6 => Some(Outcome::Cancelled),
                7 => Some(Outcome::Paused(wrq_runner::Pause::new(
                    wrq_runner::PauseKind::Cap,
                    "at size cap",
                ))),
                _ => Some(Outcome::Error("failed to start".into())),
            };
            job.written_bytes = Some(n);
            job.log_bytes = n.is_multiple_of(2).then_some(n + 1);
            if n == 0 {
                enrich(&mut job);
            } else if n == 1 {
                job.contact = wrq_core::JobContact::HostLost;
                job.attempt_number = 1;
                job.pause_requested = true;
            }
            job
        })
        .collect()
}

fn enrich(job: &mut Job) {
    job.source.owner = Some("job owner".into());
    job.ended_ms = Some(u64::MAX);
    job.references = [None, Some(3), None]
        .into_iter()
        .enumerate()
        .map(|(i, submitted_ms)| crate::JobReference {
            name: format!("alias-{i}"),
            submitted_ms,
            source: crate::Source {
                worktree: "/alias".into(),
                owner: Some("other".into()),
                ..job.source.clone()
            },
        })
        .collect();
    job.forgejo = Some(super::forgejo_source());
    job.host = Some("fixture".into());
    job.privileged_services.push("init".into());
    job.contact = wrq_core::JobContact::LostContact { since_ms: u64::MAX };
    job.grace_left_secs = Some(15);
    job.priority = Some(41);
    job.held = Some("waiting for owner".into());
    job.frozen = true;
    job.pause_requested = false;
    job.image_build_warning = Some("build logs incomplete".into());
    job.admitted = Some(serde_json::from_value(json!({"cpus":4,"memory_mib":32,"cap_secs":50,
        "disk_cap_mib":64,"cpu_rounded_from":3,"cpu_rounding":"whole cores","pool_size":8,"pool_lent":true})).unwrap());
    job.progress = Some(crate::Progress {
        waiting_for: Some("building image".into()),
        position: Some(7),
        ..crate::Progress::default()
    });
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.scratch_dir = Some("/scratch/path".into());
    attempt.last_output_ms = Some(8);
    attempt.ended_ms = Some(3_000);
    attempt.usage.written_bytes = Some(38);
    job.attempt = Some(attempt);
    job.attempt_number = 2;
    job.attempt_lines = Some(3);
    job.attempts = ["Exited","Cap","Paused","StoppedByWrq","Cancelled","Recovered"].iter().enumerate().map(|(i,reason)| {
        serde_json::from_value(json!({"attempt":i,"exit_code":-1,"signal":match i { 0=>json!({"Named":"SIGTERM"}),1=>json!("None"),_=>json!("Unknown") },
            "oom_killed":false,"error":null,"reason":reason,"ran_s":30,"started_at":1,"ended_at":31,"waited_s":25})).unwrap()
    }).collect();
}

fn ledger(fixture: &Fixture) -> Connection {
    let db = Connection::open(fixture.root.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    db
}

fn seed(count: u64) -> Fixture {
    Fixture::with_state(move |coordinator| {
        for mut job in records(count, &coordinator.state.jobs["job-1"]) {
            if job.id == "history-00000" {
                job.job_file.push_str("\n[jobs.gate.sidecars.db]\n");
            }
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    })
}

fn persist(fixture: &Fixture, count: usize, project: bool) {
    // Move the exact in-memory oracle jobs into the ledger without invoking retention.
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    fixture.configure(move |coordinator| {
        let jobs = coordinator
            .state
            .jobs
            .values()
            .filter(|job| job.phase == Phase::Ended)
            .cloned()
            .collect::<Vec<_>>();
        for job in &jobs {
            coordinator.state.jobs.remove(&job.id).unwrap();
        }
        send.send(jobs).unwrap();
    });
    let jobs = receive.recv().unwrap();
    assert_eq!(jobs.len(), count);
    write_jobs(&ledger(fixture), &jobs, project);
}

fn write_jobs(db: &Connection, jobs: &[Job], project: bool) {
    use sha2::{Digest as _, Sha256};

    let tx = db.unchecked_transaction().unwrap();
    // These list fixtures share a declaration. Build ready rows through the real
    // writer without re-parsing the declaration or committing per batch here.
    let file = project.then(|| wrq_core::JobFile::parse_saved(&jobs[0].job_file).unwrap());
    {
        let mut insert = tx
            .prepare("INSERT INTO ended_jobs(id,json) VALUES(?1,?2)")
            .unwrap();
        for job in jobs {
            let json = serde_json::to_string(job).unwrap();
            insert.execute(params![job.id, json]).unwrap();
            if let Some(file) = &file {
                let summary = crate::EndedJobSummary::from_job(job, Some(file));
                assert!(crate::ended_projection::write(
                    &tx,
                    job,
                    Some(file),
                    &summary,
                    &json,
                    &Sha256::digest(json.as_bytes()),
                    Some(&job.run),
                )
                .unwrap());
            }
        }
    }
    tx.commit().unwrap();
}

fn pages(get: impl Fn(&str) -> (u16, Value)) -> Vec<(Option<String>, Vec<Value>)> {
    let pages = page_slice(get, None, 40);
    assert!(
        pages.last().unwrap().0.is_none(),
        "list did not finish in 40 pages"
    );
    pages
}

fn page_slice(
    get: impl Fn(&str) -> (u16, Value),
    cursor: Option<&str>,
    page_count: usize,
) -> Vec<(Option<String>, Vec<Value>)> {
    let mut pages = Vec::new();
    let mut before = cursor.map_or_else(String::new, |id| format!("&before={id}"));
    for _ in 0..page_count {
        let (status, response) = get(&format!("{CLIENT}?limit={PAGE_SIZE}{before}"));
        assert_eq!(status, 200, "{response}");
        let next = response["next"].as_str().map(str::to_owned);
        let jobs = response["jobs"].as_array().unwrap().clone();
        pages.push((next.clone(), jobs));
        let Some(next) = next else {
            return pages;
        };
        before = format!("&before={next}");
    }
    pages
}

fn median_first_page(get: impl Fn(&str) -> (u16, Value)) -> std::time::Duration {
    let mut times = [std::time::Duration::ZERO; 7];
    for time in &mut times {
        let start = Instant::now();
        let (status, page) = get(CLIENT);
        *time = start.elapsed();
        assert_eq!(status, 200);
        assert_eq!(page["jobs"].as_array().unwrap().len(), 50);
    }
    times.sort_unstable();
    times[3]
}

#[test]
fn ended_client_list_matches_first_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_client_pages(0..9);
}

#[test]
fn ended_client_list_matches_second_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_client_pages(9..18);
}

#[test]
fn ended_client_list_matches_third_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_client_pages(18..27);
}

#[test]
fn ended_client_list_matches_fourth_quarter_of_7000_legacy_jobs_and_cursors() {
    compare_client_pages(27..36);
}

fn compare_client_pages(pages: std::ops::Range<usize>) {
    use std::{cmp::Reverse, sync::Arc};

    // Keep the legacy cursor and lookahead row for this slice. Each typed
    // traversal still reads from the full 7,000-job ledger.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut http = crate::http::HttpServer::bind_shared(
        "127.0.0.1:0",
        root.path(),
        "fixture",
        Arc::clone(&snapshots),
    )
    .unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let get = |path: &str| super::request(&address, "GET", path, "");
    let mut jobs = records(7_000, &coordinator.state.jobs["job-1"]);
    jobs.sort_unstable_by(|left, right| {
        let time = |job: &Job| Reverse(job.ended_ms.unwrap_or(job.submitted_ms));
        time(left)
            .cmp(&time(right))
            .then_with(|| left.id.cmp(&right.id))
    });
    let start = pages.start * PAGE_SIZE;
    let end = (pages.end * PAGE_SIZE).min(jobs.len() + 1);
    // Cursor indices are zero-based and the active job precedes the ended jobs.
    let cursor_index = start.checked_sub(2);
    let cursor = cursor_index.map(|index| jobs[index].id.as_str());
    let next = (end <= jobs.len()).then(|| jobs[end - 2].id.as_str());
    let legacy_jobs = &jobs[cursor_index.unwrap_or(0)..end.min(jobs.len())];
    let mut snapshot =
        crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    snapshot
        .client_jobs
        .extend(legacy_jobs.iter().cloned().map(Arc::new));
    snapshots
        .lock()
        .unwrap()
        .snapshot
        .store(Some(Arc::new(snapshot)));
    let old_first = (start == 0).then(|| median_first_page(get));
    let timer = Instant::now();
    let legacy = page_slice(get, cursor, pages.len());
    let legacy_time = timer.elapsed();
    assert_eq!(legacy.len(), pages.len());
    assert_eq!(legacy.last().unwrap().0.as_deref(), next);
    assert_eq!(
        legacy.iter().map(|(_, jobs)| jobs.len()).sum::<usize>(),
        end - start
    );
    let db = Connection::open(root.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    write_jobs(&db, &jobs, true);
    http.publish_list_snapshot(&mut coordinator);
    if let Some(old_first) = old_first {
        let new_first = median_first_page(get);
        eprintln!(
            "50-row first-page median: legacy slice {old_first:?}; full projection {new_first:?}"
        );
    }
    let timer = Instant::now();
    let typed = page_slice(get, cursor, pages.len());
    let typed_time = timer.elapsed();
    eprintln!(
        "{} HTTP pages: legacy {legacy_time:?}; projected {typed_time:?}",
        pages.len()
    );
    assert_eq!(typed, legacy);
}

#[test]
fn ended_client_list_preserves_order_in_a_half_backfilled_snapshot() {
    let fixture = seed(128);
    let legacy = pages(|path| fixture.get(path));
    let scoped = format!("{CLIENT}?worktree=%2Falias&id=history-00000");
    let (status, expected) = fixture.get(&scoped);
    assert_eq!(status, 200);
    let row = &expected["jobs"][0];
    assert_eq!(row["priority"], 41);
    assert_eq!(row["held"], "waiting for owner");
    assert_eq!(row["frozen"], true);
    assert_eq!(row["pause_requested"], false);
    assert_eq!(row["image_build_warning"], "build logs incomplete");
    assert_eq!(row["main_service"], "job");
    persist(&fixture, 128, false);
    let mut db = ledger(&fixture);
    // Schema-9 rows at the scan frontier may not have any key yet.
    db.execute_batch(
        "DELETE FROM ended_job_keys WHERE job_id>='history-00064';
        UPDATE ended_job_scan SET after_id='history-00063',last_id='history-00127'",
    )
    .unwrap();
    assert_eq!(ended_jobs::backfill_batch(&mut db).unwrap(), 64);
    let mixed = pages(|path| fixture.get(path));
    assert_eq!(mixed, legacy);
    for job in mixed
        .iter()
        .flat_map(|(_, jobs)| jobs)
        .filter(|job| job["phase"] == "Ended")
    {
        let old: OldJob = serde_json::from_value(job.clone()).unwrap();
        assert_eq!(serde_json::to_value(old).unwrap(), *job);
    }
    let (status, actual) = fixture.get(&scoped);
    assert_eq!(status, 200);
    assert_eq!(actual["jobs"], expected["jobs"]);
    assert_eq!(actual["jobs"][0]["name"], "alias-2");
    assert_eq!(actual["jobs"][0]["source"]["owner"], "job owner");
    let (status, primary) = fixture.get(&format!("{CLIENT}?worktree=%2Fa&id=history-00000"));
    assert_eq!(status, 200);
    assert_eq!(primary["jobs"][0]["name"], "gate");
    let (status, after_large_time) = fixture.get(&format!("{CLIENT}?limit=1&before=history-00000"));
    assert_eq!(status, 200);
    assert_ne!(after_large_time["jobs"][0]["id"], "history-00000");
    assert_ne!(
        fixture.get(&format!("{scoped}&before=history-00001")).0,
        200
    );

    let reader = ledger(&fixture);
    let snapshot = reader.unchecked_transaction().unwrap();
    let pending = ended_read::pending(&snapshot).unwrap();
    assert_eq!(pending.len(), 64);
    assert_eq!(ended_jobs::backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(ended_read::pending(&snapshot).unwrap(), pending);
    let ready_count = |connection: &Connection| {
        connection
            .query_row(
                "SELECT count(*) FROM ended_job_keys WHERE cursor_ms IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(ready_count(&snapshot), 64);
    assert_eq!(ready_count(&db), 128);
    assert_eq!(
        ended_read::legacy(&snapshot, &pending[0]).unwrap().id,
        pending[0]
    );
    snapshot.commit().unwrap();
    assert_eq!(ended_read::pending(&reader).unwrap(), [] as [String; 0]);
}

#[test]
fn ended_client_list_never_creates_a_missing_ledger() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let _error = ended_read::open(root.path()).unwrap_err();
    assert!(!root.path().join("state.sqlite").exists());
}

#[test]
fn ended_client_list_rejects_invalid_unsigned_columns() {
    let db = Connection::open_in_memory().unwrap();
    let mut query = db
        .prepare("SELECT 'not an unsigned field' AS time")
        .unwrap();
    let mut rows = query.query([]).unwrap();
    let error = ended_read::unsigned(rows.next().unwrap().unwrap(), "time").unwrap_err();
    assert_eq!(error.to_string(), "invalid unsigned ended-job column time");
}

#[test]
fn ended_client_list_reads_zero_payload_bytes_over_100000_ready_rows() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let db = Connection::open(root.path().join("state.sqlite")).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    db.execute_batch("BEGIN;
        WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<100000)
        INSERT INTO ended_jobs (id,json,name,project,worktree,outcome,submitted_ms,cursor_ms,contact,
            frozen,pause_requested,attempt_number,has_progress,main_service)
        SELECT printf('ended-%06d',n),'not a payload','gate','wrq','/tree','passed',n,n,'running',0,0,0,0,'' FROM ids;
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
    let read = ended_read::open(root.path()).unwrap();
    // A successful query under this authorizer cannot even prepare a statement reading a payload.
    read.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Read {
            column_name: "json",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let _denied = read
        .prepare("SELECT json FROM ended_jobs LIMIT 1")
        .unwrap_err();
    let mut snapshot =
        crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    snapshot.client_jobs.clear();
    let request = Request::new("ls");
    let tx = read.unchecked_transaction().unwrap();
    let rows = ended_list::rows(
        &tx,
        &snapshot,
        ended_list::Filter::Client(&request),
        None,
        51,
    )
    .unwrap()
    .unwrap();
    assert_eq!(rows.len(), 51);
    assert_eq!(rows[0].id, "ended-100000");
    for row in rows {
        assert!(row.job.is_none());
        let summary = ended_client_list::read(&tx, &snapshot, &request, &row.id).unwrap();
        assert_eq!(summary.id, row.id);
        assert_eq!(
            serde_json::to_value(summary.outcome).unwrap(),
            json!("Passed")
        );
    }
}
