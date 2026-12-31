// r[verify storage.sample-rows]
#[test]
fn attributes_and_optional_counters_round_trip() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut value = sample("sidecar", None);
    value.job_name = Some("test".into());
    value.source_project = Some("project".into());
    value.kind = Some("container".into());
    value.host = Some("host".into());
    value.service = Some("db".into());
    value.cpu_throttled_usec = Some(123);
    value.cpu_pressure_usec = Some(500);
    value.host_cpu_pressure = vec![
        wrq_runner::HostPressureSegment {
            start_ms: 10,
            end_ms: 20,
            share_ppm: 31_000,
        },
        wrq_runner::HostPressureSegment {
            start_ms: 30,
            end_ms: 40,
            share_ppm: 50_000,
        },
    ];
    value.memory_peak = Some(7 << 30);
    value.final_sample = true;
    let mut same_time = value.clone();
    same_time.host_cpu_pressure.clear();
    store
        .write_batch(&[value.clone(), same_time.clone()])
        .unwrap();
    assert_eq!(
        store.read(&value.container, 0, 200).unwrap(),
        vec![value, same_time]
    );
    store.retain(60_000, 0, 120_000).unwrap();
    let remaining_segments: i64 = store
        .0
        .query_row("SELECT count(*) FROM sample_host_pressure", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining_segments, 0);
}

fn finish_test(
    store: Option<&std::sync::Mutex<SqliteSampleStore>>,
    job: &crate::Job,
    attempt: &wrq_runner::Attempt,
) -> Result<(), super::StoreError> {
    super::finish(store, job, attempt, &wrq_core::AdmitByHistory::default())
}

fn job() -> crate::Job {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
        1000,
    )
    .unwrap();
    let submission = crate::manager_tests::tla_submission();
    coordinator.submit(&submission, 1).unwrap();
    let mut job = coordinator.state.jobs[&submission.id].clone();
    job.host = Some("host1".into());
    job
}

fn wire(final_sample: bool) -> wrq_runner::WireSample {
    wrq_runner::WireSample {
        container_id: "c1".into(),
        job_id: "label".into(),
        service: Some("db".into()),
        kind: Some("container".into()),
        ts_ms: 5000,
        cpu_usage: 1500,
        memory_usage: 1 << 20,
        usage_usec: Some(9_000_000),
        throttled_usec: Some(40),
        cpu_pressure_usec: Some(500),
        host_cpu_pressure: vec![wrq_runner::HostPressureSegment {
            start_ms: 1000,
            end_ms: 5000,
            share_ppm: 100_000,
        }],
        memory_peak: Some(2 << 20),
        final_sample,
        ..Default::default()
    }
}

#[test]
fn a_wire_sample_is_stored_with_its_jobs_attributes() {
    let job = job();
    let stored = super::stored(&wire(false), &job);
    assert_eq!(stored.cpu_pressure_usec, Some(500));
    assert_eq!(stored.host_cpu_pressure, wire(false).host_cpu_pressure);
    assert_eq!(
        (
            stored.container.job_id.as_str(),
            stored.cpu_usage,
            stored.job_name.as_deref(),
            stored.source_project.as_deref(),
            stored.host.as_deref(),
            stored.service.as_deref(),
            stored.memory_peak,
            stored.cpu_throttled_usec,
        ),
        (
            job.id.as_str(),
            1.5,
            Some(job.name.as_str()),
            Some(job.source.project.as_str()),
            Some("host1"),
            Some("db"),
            Some(2 << 20),
            Some(40),
        )
    );
    assert_eq!(
        stored.final_cpu_usec, None,
        "only a final sample carries its total"
    );
    assert_eq!(
        super::stored(&wire(true), &job).final_cpu_usec,
        Some(9_000_000)
    );
    let mut without_cpu = wire(true);
    without_cpu.usage_usec = None;
    let value = super::stored(&without_cpu, &job);
    assert!(value.final_sample);
    assert_eq!(value.final_cpu_usec, None);
}

#[test]
fn kept_samples_are_written_and_a_failed_write_loses_only_that_batch() {
    let job = job();
    let store =
        std::sync::Mutex::new(SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap());
    super::keep(Some(&store), &job, None, &[]);
    super::keep(None, &job, None, &[wire(false)]);
    super::keep(Some(&store), &job, None, &[wire(false), wire(true)]);
    let id = ContainerId {
        container_id: "c1".into(),
        job_id: job.id.clone(),
    };
    assert_eq!(store.lock().unwrap().read(&id, 0, 10_000).unwrap().len(), 2);
    store
        .lock()
        .unwrap()
        .0
        .execute("DROP TABLE samples", [])
        .unwrap();
    super::keep(Some(&store), &job, None, &[wire(false)]);
}

#[test]
fn a_store_that_cannot_open_is_none() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(super::open_beside(&dir.path().join("missing")).is_none());
    assert!(super::open_beside(dir.path()).is_some());
}

#[test]
fn concurrent_metric_initialization_preserves_the_first_writers_samples() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(super::FILE);
    let mut delayed = rusqlite::Connection::open(&path).unwrap();
    SqliteSampleStore::check_existing_schema(&path).unwrap();

    let first = SqliteSampleStore::open(&path).unwrap();
    let value = sample("one", None);
    first.write(&value).unwrap();
    super::sqlite::initialize(&mut delayed).unwrap();
    let reopened = SqliteSampleStore::open(&path).unwrap();
    assert_eq!(reopened.read(&value.container, 0, 1000).unwrap(), [value]);
}

#[test]
fn opening_a_read_only_metric_store_cannot_switch_journal_mode() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(super::FILE);
    let store = SqliteSampleStore::open(&path).unwrap();
    let value = sample("one", None);
    store.write(&value).unwrap();
    store.0.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
    drop(store);

    let uri = format!("file:{}?mode=ro", path.display());
    let error = SqliteSampleStore::open(std::path::Path::new(&uri)).err().unwrap();
    assert_eq!(
        error.downcast_ref::<rusqlite::Error>().unwrap().sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly)
    );
    let reopened = SqliteSampleStore::open(&path).unwrap();
    assert_eq!(reopened.read(&value.container, 0, 1000).unwrap(), [value]);
}

#[test]
fn opening_a_read_only_empty_metric_store_cannot_leave_a_partial_schema() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(super::FILE);
    std::fs::File::create(&path).unwrap();
    let uri = format!("file:{}?mode=ro", path.display());
    let error = SqliteSampleStore::open(std::path::Path::new(&uri))
        .err()
        .unwrap();
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .unwrap()
            .sqlite_error_code(),
        Some(rusqlite::ErrorCode::ReadOnly)
    );
    assert_eq!(path.metadata().unwrap().len(), 0);

    let store = SqliteSampleStore::open(&path).unwrap();
    let value = sample("one", None);
    store.write(&value).unwrap();
    assert_eq!(store.read(&value.container, 0, 1000).unwrap(), [value]);
}

// r[verify storage.startup-preflight]
#[test]
fn rejects_legacy_sample_store_without_mutation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("samples.sqlite");
    let wal = dir.path().join("samples.sqlite-wal");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE attempt_profiles (job_id TEXT, attempt INTEGER, buckets TEXT);
         INSERT INTO attempt_profiles VALUES ('job', 1, '[null,2]');",
    )
    .unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let before_wal = std::fs::read(&wal).unwrap();
    let error = SqliteSampleStore::open(&path).err().unwrap();
    assert!(error
        .to_string()
        .contains("use a fresh samples.sqlite database"));
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert_eq!(std::fs::read(wal).unwrap(), before_wal);
}

// r[verify storage.startup-preflight]
#[test]
fn rejects_an_incomplete_metric_store_with_the_current_version() {
    for damage in ["DROP TABLE samples", "ALTER TABLE samples DROP COLUMN interval_ms"] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("samples.sqlite");
        let store = SqliteSampleStore::open(&path).unwrap();
        store.0.execute_batch(damage).unwrap();
        drop(store);
        let before = std::fs::read(&path).unwrap();
        let error = SqliteSampleStore::check_existing_schema(&path).unwrap_err();
        assert!(error.to_string().contains("invalid metric store schema"), "{error}");
        let open_error = SqliteSampleStore::open(&path).err().unwrap();
        assert_eq!(open_error.to_string(), error.to_string());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
fn write_and_read() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let value = sample("one", None);
    store.write(&value).unwrap();
    assert_eq!(store.read(&value.container, 0, 200).unwrap(), vec![value]);
}

#[test]
fn reopen_preserves_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("samples.sqlite");
    let value = sample("one", None);
    SqliteSampleStore::open(&path)
        .unwrap()
        .write(&value)
        .unwrap();
    let store = SqliteSampleStore::open(&path).unwrap();
    assert_eq!(store.read(&value.container, 0, 200).unwrap(), vec![value]);
}

#[test]
fn window_totals_aggregate_one_job_and_empty_ranges() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut value = sample("one", None);
    value.host = Some("host1".into());
    value.cpu_usage = 2.0;
    value.memory_usage = 1 << 30;
    store.write(&value).unwrap();
    let totals = store.window_totals(100, 100).unwrap();
    assert_eq!(totals.len(), 1);
    assert_eq!(totals[0].host.as_deref(), Some("host1"));
    assert!((totals[0].cpu_hours - 10.0 / 3600.0).abs() < 1e-9);
    assert!((totals[0].memory_gib_hours - 5.0 / 3600.0).abs() < 1e-9);
    assert_eq!(store.window_totals(101, 200).unwrap(), []);
    let mut other = value.clone();
    other.host = None;
    store.write(&other).unwrap();
    assert_eq!(store.window_totals(100, 100).unwrap().len(), 2);
}

#[test]
fn window_totals_include_samples_from_more_than_500_jobs() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let samples: Vec<_> = (0..501)
        .map(|n| {
            let mut value = sample(&format!("container-{n}"), None);
            value.container.job_id = format!("job-{n}");
            value.host = Some("host1".into());
            value.cpu_usage = 1.0;
            value.memory_usage = 1 << 30;
            value
        })
        .collect();
    store.write_batch(&samples).unwrap();
    let totals = store.window_totals(0, 200).unwrap();
    assert_eq!(totals.len(), 1);
    assert!((totals[0].cpu_hours - 501.0 * 5.0 / 3600.0).abs() < 1e-9);
    assert!((totals[0].memory_gib_hours - 501.0 * 5.0 / 3600.0).abs() < 1e-9);
    assert_eq!(store.window_totals(101, 200).unwrap(), []);
}

#[test]
fn settlement_stores_profile_and_retry_is_idempotent() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let job = &coordinator.state.jobs["job-1"];
    let store =
        std::sync::Mutex::new(SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap());
    let mut reading = sample("main", None);
    reading.container.job_id.clone_from(&job.id);
    reading.ts_ms = 11_000;
    reading.interval_ms = Some(10_000);
    reading.reading_count = Some(10);
    reading.cpu_usage = 0.5;
    store.lock().unwrap().write(&reading).unwrap();
    let mut short = reading.clone();
    short.ts_ms = 21_000;
    short.reading_count = Some(4);
    store.lock().unwrap().write(&short).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1000;
    attempt.ended_ms = Some(21_000);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    store.lock().unwrap().0.execute_batch("CREATE TRIGGER fail_figures BEFORE INSERT ON run_figures BEGIN SELECT RAISE(ABORT, 'retry'); END;").unwrap();
    finish_test(Some(&store), job, &attempt).unwrap_err();
    store
        .lock()
        .unwrap()
        .0
        .execute_batch("DROP TRIGGER fail_figures")
        .unwrap();
    finish_test(Some(&store), job, &attempt).unwrap();
    finish_test(Some(&store), job, &attempt).unwrap();
    let profile = store
        .lock()
        .unwrap()
        .last_profile(
            &job.figures_key().unwrap(),
            1,
            1,
            wrq_core::CpuPercentile::Median,
            8.0,
        )
        .unwrap();
    assert_eq!(profile, Some(vec![Some(0.5)]));
}

#[test]
fn settlement_preserves_usage_above_old_quota_for_later_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.job_file = format!("[jobs.{}]\nkind='container'\ncpus=4\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n", job.name);
    let store =
        std::sync::Mutex::new(SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap());
    for container in ["main", "sidecar"] {
        let mut reading = sample(container, None);
        reading.container.job_id.clone_from(&job.id);
        reading.ts_ms = 11_000;
        reading.interval_ms = Some(10_000);
        reading.reading_count = Some(10);
        reading.cpu_usage = 3.0;
        store.lock().unwrap().write(&reading).unwrap();
    }
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1000;
    attempt.ended_ms = Some(11_000);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    finish_test(Some(&store), &job, &attempt).unwrap();
    let store = store.lock().unwrap();
    let key = job.figures_key().unwrap();
    assert_eq!(
        store
            .last_profile(&key, 1, 1, wrq_core::CpuPercentile::Median, 8.0)
            .unwrap(),
        Some(vec![Some(6.0)])
    );
    assert_eq!(
        store
            .last_profile(&key, 1, 1, wrq_core::CpuPercentile::Median, 4.0)
            .unwrap(),
        Some(vec![Some(4.0)])
    );
}

#[test]
fn settlement_does_not_invent_figures_without_samples_and_reports_store_errors() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let job = &coordinator.state.jobs["job-1"];
    let store =
        std::sync::Mutex::new(SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap());
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.started_ms = 1000;
    attempt.ended_ms = Some(2000);
    finish_test(Some(&store), job, &attempt).unwrap();
    assert!(store
        .lock()
        .unwrap()
        .attempt_figures(&job.id, 0)
        .unwrap()
        .is_none());
    store
        .lock()
        .unwrap()
        .0
        .execute("DROP TABLE run_figures", [])
        .unwrap();
    finish_test(Some(&store), job, &attempt).unwrap_err();
}

#[test]
fn settlement_keeps_key_outcome_and_ignores_unfinished_attempts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    let store =
        std::sync::Mutex::new(SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap());
    let mut value = sample("main", None);
    value.container.job_id.clone_from(&job.id);
    value.ts_ms = 5000;
    store.lock().unwrap().write(&value).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1000;
    attempt.ended_ms = Some(10_000);
    finish_test(None, &job, &attempt).unwrap();
    finish_test(Some(&store), &job, &attempt).unwrap();
    assert_eq!(
        store.lock().unwrap().attempt_figures(&job.id, 0).unwrap(),
        None
    );
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = false;
    finish_test(Some(&store), &job, &attempt).unwrap();
    assert_eq!(
        store.lock().unwrap().attempt_figures(&job.id, 0).unwrap(),
        None
    );
    attempt.cleaned = true;
    for (number, outcome, expected) in [
        (0, wrq_runner::Outcome::Passed, "passed"),
        (1, wrq_runner::Outcome::Failed(1), "failed"),
        (2, wrq_runner::Outcome::Oom, "oom"),
        (3, wrq_runner::Outcome::Cancelled, "other"),
    ] {
        job.attempt_number = number;
        attempt.outcome = Some(outcome);
        finish_test(Some(&store), &job, &attempt).unwrap();
        let db = store.lock().unwrap();
        let stored: String =
            db.0.query_row(
                "SELECT outcome FROM run_figures WHERE job_id=?1 AND attempt=?2",
                rusqlite::params![job.id, i64::try_from(number).unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, expected);
    }
    let container_key = crate::run_figures::FiguresKey::Container {
        project: job.source.project.clone(),
        job: job.name.clone(),
    };
    assert_eq!(
        store
            .lock()
            .unwrap()
            .last_attempts(&container_key, 10)
            .unwrap()
            .iter()
            .map(|attempt| attempt.attempt)
            .collect::<Vec<_>>(),
        [2, 1, 0]
    );
    let config = wrq_core::HostConfig::parse("[cpus]\ngeneral=[0]\ntla=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\n").unwrap().only_forgejo().unwrap().clone();
    job.ci = Some(
        crate::forgejo_job::ci_job_request(
            "handle",
            "o/r",
            crate::forgejo_job::CiProfile::DEFAULT,
            &config,
        )
        .unwrap(),
    );
    job.attempt_number = 4;
    finish_test(Some(&store), &job, &attempt).unwrap();
    let db = store.lock().unwrap();
    let key: Option<String> =
        db.0.query_row(
            "SELECT key_kind FROM run_figures WHERE job_id=?1 AND attempt=4",
            [&job.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(key, None);
    drop(db);
    job.forgejo = Some(crate::http_tests::forgejo_source());
    job.ci.as_mut().unwrap().workflow_id = Some("checks.yml".into());
    job.attempt_number = 5;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    finish_test(Some(&store), &job, &attempt).unwrap();
    let db = store.lock().unwrap();
    let recent = db.last_attempts(&job.figures_key().unwrap(), 10).unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!((&recent[0].job, recent[0].attempt), (&job.id, 5));
}
