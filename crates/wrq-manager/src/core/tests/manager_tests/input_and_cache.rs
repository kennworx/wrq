// r[verify api.critical]
#[test]
fn critical_submission_is_checked_on_arrival() {
    let dir = tempfile::tempdir().unwrap();
    let config = wrq_core::HostConfig::parse(
        "
[cpus]
general = [0, 1]
tla = [2, 3]
[memory]
total = \"16GiB\"
reserve = \"2GiB\"
[critical]
projects = [\"wrq\"]
owners = [\"sergey\"]
",
    )
    .unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();

    // Unauthorized project is rejected immediately on arrival.
    let mut denied = crate::fixtures::container_submission("crit-denied").unwrap();
    denied.critical = true;
    denied.source.project = "other".into();
    denied.source.owner = Some("sergey".into());
    let err = coordinator.submit(&denied, 0).unwrap_err().to_string();
    assert!(err.contains("critical jobs are not permitted"), "{err}");

    // Unauthorized owner is rejected immediately on arrival.
    let mut wrong_owner = crate::fixtures::container_submission("crit-owner").unwrap();
    wrong_owner.critical = true;
    wrong_owner.source.project = "wrq".into();
    wrong_owner.source.owner = Some("someone-else".into());
    assert!(coordinator.submit(&wrong_owner, 0).is_err());

    // Allowed project + owner succeeds and persists `critical = true`.
    let mut allowed = crate::fixtures::container_submission("crit-ok").unwrap();
    allowed.critical = true;
    allowed.source.project = "wrq".into();
    allowed.source.owner = Some("sergey".into());
    let job = coordinator.submit(&allowed, 0).unwrap();
    assert!(job.critical);

    // Pool coordinator checks configured pool hosts' critical allowlist too.
    let pool_dir = tempfile::tempdir().unwrap();
    let host_cfg = wrq_core::HostConfig::parse(
        "[cpus]\ngeneral = [0, 1]\ntla = [2, 3]\n[memory]\ntotal = \"16GiB\"\nreserve = \"2GiB\"\n[critical]\nprojects = [\"wrq\"]\n",
    )
    .unwrap();
    let pool = wrq_core::Pool::new(
        vec![wrq_core::PoolHost {
            name: "a".into(),
            context: "a".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(host_cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    let mut pool_coord = Manager::open_pool(
        SqliteStore::open(&pool_dir.path().join("state.sqlite")).unwrap(),
        pool_dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let pool_job = pool_coord.submit(&allowed, 0).unwrap();
    assert!(pool_job.critical);
}

#[test]
fn http_logs_repeated_reads_and_db_omitted_markers() {
    let dir = tempfile::tempdir().unwrap();
    let attempts = dir.path().join("attempts");
    std::fs::create_dir_all(&attempts).unwrap();
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "db-log".into();
    let lines = vec![wrq_runner::LogLine {
        sequence: 3,
        newline: true,
        timestamp_ms: 10,
        service: "job".into(),
        stream: wrq_runner::Stream::Stdout,
        text: "hello".into(),
    }];
    wrq_runner::AttemptStore::save_attempt(&db, &attempt, 10).unwrap();
    wrq_runner::AttemptLogStore::save_logs(
        &db,
        "db-log",
        wrq_runner::AttemptLogMeta {
            ended: true,
            next_log_sequence: 5,
            omitted: 2,
        },
        &lines,
    )
    .unwrap();
    let db_source = crate::http_logs::open(dir.path(), "db-log")
        .unwrap()
        .unwrap();
    let mut seen = Vec::new();
    let facts = crate::http_logs::scan_reusing(&db_source, |_, line| {
        seen.push(line.text.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(facts.total, 3);
    assert!(seen[0].contains("omitted"));
    assert_eq!(seen[1], "hello");
    assert!(seen[2].contains("omitted"));

    let mut tail = lines;
    tail[0].sequence = 1;
    crate::build_log::save_tail(dir.path(), "file-log", &tail, None).unwrap();
    let source = crate::http_logs::open(dir.path(), "file-log").unwrap().unwrap();
    crate::build_log::save_tail(dir.path(), "file-log", &[], None).unwrap();
    for _ in 0..2 {
        let facts = crate::http_logs::scan_reusing(&source, |_, line| {
            assert_eq!(line.text, "hello");
            Ok(())
        }).unwrap();
        assert_eq!(facts.total, 1);
        assert!(facts.ended);
    }
    assert_eq!(crate::http_logs::count(dir.path(), "file-log"), Some(0));

    // Cover pool-level critical allowlist check in Manager::check_critical_allowed.
    let pdir = tempfile::tempdir().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla = []\ngeneral = [0, 1, 2, 3]\n[memory]\ntotal = \"8GiB\"\nreserve = \"1GiB\"\n[critical]\nprojects = [\"test\"]\n",
    )
    .unwrap();
    let pool = wrq_core::Pool::new(
        vec![wrq_core::PoolHost {
            name: "a".into(),
            context: "a".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        100,
    )
    .unwrap();
    let mut pc = Manager::open_pool(
        SqliteStore::open(&pdir.path().join("state.sqlite")).unwrap(),
        pdir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut crit = crate::fixtures::container_submission("crit-pool").unwrap();
    crit.critical = true;
    pc.submit(&crit, 1_000).unwrap();
    let mut denied = crate::fixtures::container_submission("crit-denied").unwrap();
    denied.critical = true;
    denied.source.project = "other".into();
    assert!(pc.submit(&denied, 1_000).is_err());
}

#[test]
fn tla_extra_files_exit65_and_unseeded_simulate_cache_rules() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\njar_version='1.8'\n",
    )
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Manager::open(store, dir.path().join("root"), cfg, 30_000).unwrap();

    // 1. TLA job with extra_files + unseeded simulate is accepted when extra_file is present.
    let job_file = "[jobs.sim]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']\nextra_files=['traces/t1.ndjson']\nsimulate={ depth=20, num=100 }\n";
    let parsed = wrq_core::JobFile::parse(job_file).unwrap();
    let tla_job = parsed.tla("sim").unwrap().unwrap();
    let resolved = tla_job.cfgs[0].resolved_settings(tla_job);
    let opts = resolved.identity_options(&tla_job.tlc_opts);
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: "model/Spec.tla".into(),
                bytes: b"---- MODULE Spec ----\n====\n".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: b"INIT Init\n".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/traces/t1.ndjson".into(),
                bytes: b"{}\n".to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let id = wrq_core::tla_id(&wrq_core::tla_manifest("Spec", &contents, &opts, "tlc 1.8"));
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&contents.tarball().unwrap()).unwrap();
    let sub = Submission {
        id: id.clone(),
        source: submission().source,
        job_file: job_file.into(),
        name: "sim".into(),
        args: vec![],
        archive: STANDARD.encode(enc.finish().unwrap()),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "tlc 1.8".into(),
        }),
        expect_source_sha256: None,
    };
    let job = coord.submit(&sub, 1_000).unwrap();
    assert_eq!(job.id, id);
    assert_eq!(job.phase, Phase::Queued);

    // Mark Ended + Passed (and remove from ledger as a finished attempt): unseeded simulate MUST NOT be reused.
    let _ = coord.cancel(&id, 1_500).unwrap();
    let entry = coord.state.jobs.get_mut(&id).unwrap();
    entry.phase = Phase::Ended;
    entry.outcome = Some(Outcome::Passed);
    let job2 = coord.submit(&sub, 2_000).unwrap();
    assert_eq!(
        job2.phase,
        Phase::Queued,
        "unseeded simulate must not reuse Ended cache"
    );

    // 2. Outcome::Failed(65) on ordinary TLA job MUST NOT be reused from cache.
    let sub2 = tla_submission();
    let id2 = sub2.id.clone();
    let _ = coord.submit(&sub2, 3_000).unwrap();
    let _ = coord.cancel(&id2, 3_500).unwrap();
    let entry2 = coord.state.jobs.get_mut(&id2).unwrap();
    entry2.phase = Phase::Ended;
    entry2.outcome = Some(Outcome::Failed(wrq_runner::TLA_PARSE_ERROR_EXIT));
    let job_parse = coord.submit(&sub2, 4_000).unwrap();
    assert_eq!(
        job_parse.phase,
        Phase::Queued,
        "exit 65 parse error must not be cached"
    );
}

// r[verify jobs.model-cache]
#[test]
fn submission_no_cache_bypasses_ended_tla_cache() {
    let dir = tempfile::TempDir::new().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n",
    )
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Manager::open(store, dir.path().join("root"), cfg, 30_000).unwrap();

    let mut sub = tla_submission();
    let id = sub.id.clone();
    let _ = coord.submit(&sub, 1_000).unwrap();

    // While still live (Queued), even no_cache = true reuses the live job.
    sub.no_cache = true;
    let live = coord.submit(&sub, 1_200).unwrap();
    assert_eq!(live.phase, Phase::Queued);
    assert_eq!(live.attempt_number, 0);

    sub.no_cache = false;
    let _ = coord.cancel(&id, 1_500).unwrap();
    let entry = coord.state.jobs.get_mut(&id).unwrap();
    entry.phase = Phase::Ended;
    entry.outcome = Some(Outcome::Passed);

    // Without no_cache, returns cached Ended job.
    let cached = coord.submit(&sub, 2_000).unwrap();
    assert_eq!(cached.phase, Phase::Ended);

    // With no_cache = true, starts a fresh Queued attempt.
    sub.no_cache = true;
    let fresh = coord.submit(&sub, 3_000).unwrap();
    assert_eq!(fresh.phase, Phase::Queued);

    // Non-container submissions carrying expect_source_sha256 are rejected before cache reuse.
    sub.no_cache = false;
    sub.expect_source_sha256 = Some(format!("sha256:{}", "a".repeat(64)));
    let err = coord.submit(&sub, 4_000).unwrap_err().to_string();
    assert!(err.contains("uploaded container jobs"), "{err}");
}
