use crate::{
    historical_log::HistoricalLog as AttemptLogState,
    http_attempt_log::{answer, AttemptLogAnswer},
};
use std::time::Duration;
use wrq_core::UnixMillis;

#[test]
fn default_source_reports_unreachable() {
    use crate::http_attempt_log::{HistoricalLogSource, NoHistory};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    assert!(matches!(
        NoHistory.historical(&coordinator.state.jobs["job-1"], 1),
        Err(AttemptLogState::Unreachable)
    ));
}

#[test]
fn local_source_selects_the_recorded_attempt_and_retention() {
    use crate::http_attempt_log::{HistoricalLogSource, LocalHistory};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("fixture".into());
    crate::fixtures::long_log(root.path(), "Ended", 10).unwrap();
    let attempts = root.path().join("attempts");
    let config = wrq_runner::RunnerConfig::default();
    let source = LocalHistory::new(root.path().to_owned(), "fixture".into(), (&config).into());
    let snapshot = source.historical(job, 1).unwrap();
    assert_eq!(snapshot.attempts_root, attempts);
    assert_eq!(snapshot.attempt_id, "job-1");
    assert_eq!(
        source.retention("fixture").unwrap().retention_age_secs,
        config.retention_age.as_secs()
    );
    assert!(source.retention("other").is_none());
    let mut stored = wrq_runner::read_attempt_readonly(&attempts, "job-1")
        .unwrap()
        .unwrap();
    stored.host = "other".into();
    wrq_runner::save_attempt_to_db(&attempts, &stored).unwrap();
    assert!(matches!(
        source.historical(job, 1),
        Err(AttemptLogState::Missing)
    ));
    stored.host = "fixture".into();
    stored.id = "different".into();
    wrq_runner::save_attempt_to_db(&attempts, &stored).unwrap();
    wrq_runner::delete_attempt_from_db(&attempts, "job-1").unwrap();
    assert!(matches!(
        source.historical(job, 1),
        Err(AttemptLogState::Missing)
    ));
    assert!(matches!(
        source.historical(job, 0),
        Err(AttemptLogState::Missing)
    ));
    assert!(matches!(
        source.historical(job, 2),
        Err(AttemptLogState::Missing)
    ));
    std::fs::create_dir_all(root.path().join("attempts/expired")).unwrap();
    std::fs::write(root.path().join("attempts/expired/job-1"), "").unwrap();
    assert!(matches!(
        source.historical(job, 1),
        Err(AttemptLogState::Expired)
    ));
    job.host = Some("other".into());
    assert!(matches!(
        source.historical(job, 1),
        Err(AttemptLogState::Unreachable)
    ));
}

#[test]
fn remote_source_checks_the_owning_runner_and_distinguishes_expiration() {
    use crate::{
        http_attempt_log::{HistoricalLogSource, RemoteHistory},
        runner_transport::{RunnerClient, RunnerReply, RunnerRequest},
    };
    struct Expired;
    impl RunnerClient for Expired {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            anyhow::ensure!(
                request.verb == "runner-log-check" && request.id == "job-1",
                "unexpected runner request"
            );
            Ok(RunnerReply {
                host: Some("fixture".into()),
                log_state: Some(crate::historical_cache::Remote::Expired),
                ..RunnerReply::default()
            })
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("fixture".into());
    let mut runners = crate::runner_transport::Runners::new();
    runners.insert("fixture".into(), std::sync::Arc::new(Expired));
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let source = RemoteHistory::new(root.path().to_owned(), runners, snapshots);
    assert!(matches!(
        source.historical(job, 1),
        Err(AttemptLogState::Expired)
    ));
    assert!(source.retention("fixture").is_none());
    assert!(matches!(
        source.historical(job, 0),
        Err(AttemptLogState::Missing)
    ));
}

#[test]
fn remote_source_fetches_verified_snapshot_and_publishes_known_policy() {
    use crate::{
        http_attempt_log::{HistoricalLogSource, RemoteHistory},
        runner_transport::{RunnerClient, RunnerReply, RunnerRequest},
    };
    struct Kept;
    impl RunnerClient for Kept {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            anyhow::ensure!(request.id == "job-1", "unexpected attempt");
            match request.verb.as_str() {
                "runner-log-check" => Ok(RunnerReply {
                    host: Some("0".into()),
                    log_state: Some(crate::historical_cache::Remote::Kept),
                    ..RunnerReply::default()
                }),
                "runner-recover" => Ok(RunnerReply {
                    host: Some("0".into()),
                    attempt: Some(crate::pool_service_tests::ended_attempt()),
                    ..RunnerReply::default()
                }),
                other => anyhow::bail!("unexpected request {other}"),
            }
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("0".into());
    let config = wrq_runner::RunnerConfig::default();
    coordinator
        .retention_policies
        .insert("0".into(), (&config).into());
    let snapshots = crate::http::ListSnapshots::shared("0");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let mut runners = crate::runner_transport::Runners::new();
    runners.insert("0".into(), std::sync::Arc::new(Kept));
    let source = RemoteHistory::new(root.path().to_owned(), runners, snapshots);
    let snapshot = source
        .historical(&coordinator.state.jobs["job-1"], 1)
        .unwrap();
    assert!(
        wrq_runner::attempt_version_readonly(&snapshot.attempts_root, &snapshot.attempt_id)
            .is_some()
    );
    assert_eq!(snapshot.stale_as_of, None);
    drop(snapshot);
    let cached = source
        .historical(&coordinator.state.jobs["job-1"], 1)
        .unwrap();
    assert!(cached.stale_as_of.is_some());
    let cache = root.path().join(crate::http_attempt_log::HTTP_CACHE_DIR);
    let now = UnixMillis::from_millis(u64::MAX);
    crate::http_attempt_log::maintain_http_cache(&cache, now, Duration::ZERO, &|_| true).unwrap();
    assert!(
        wrq_runner::attempt_version_readonly(&cached.attempts_root, &cached.attempt_id).is_some()
    );
    drop(cached);
    crate::http_attempt_log::maintain_http_cache(&cache, now, Duration::ZERO, &|_| true).unwrap();
    assert!(!cache.join("job-1").exists());
    assert_eq!(
        source.retention("0").unwrap().retention_age_secs,
        config.retention_age.as_secs()
    );
    assert!(source.retention("other").is_none());
}

#[test]
fn concurrent_current_log_fetch_cannot_replace_the_coordinators_newer_snapshot() {
    use crate::{
        http_attempt_log::{HistoricalLogSource, RemoteHistory},
        runner_transport::{RunnerClient, RunnerReply, RunnerRequest},
    };
    use std::sync::{mpsc, Arc, Mutex};
    struct Delayed {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl RunnerClient for Delayed {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            match request.verb.as_str() {
                "runner-log-check" => Ok(RunnerReply {
                    host: Some("0".into()),
                    log_state: Some(crate::historical_cache::Remote::Kept),
                    ..Default::default()
                }),
                "runner-recover" => {
                    self.entered.send(())?;
                    self.release
                        .lock()
                        .map_err(|_error| anyhow::anyhow!("release lock poisoned"))?
                        .recv_timeout(std::time::Duration::from_secs(3))?;
                    let mut attempt = crate::pool_service_tests::ended_attempt();
                    attempt.started_ms = 100;
                    Ok(RunnerReply {
                        host: Some("0".into()),
                        attempt: Some(attempt),
                        ..Default::default()
                    })
                }
                other => anyhow::bail!("unexpected request {other}"),
            }
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    let job = job.clone();
    let (entered, ready) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let mut runners = crate::runner_transport::Runners::new();
    runners.insert(
        "0".into(),
        Arc::new(Delayed {
            entered,
            release: Mutex::new(proceed),
        }),
    );
    let source = RemoteHistory::new(
        root.path().to_owned(),
        runners,
        crate::http::ListSnapshots::shared("0"),
    );
    let other = source.clone();
    let other_job = job.clone();
    let reader = std::thread::spawn(move || {
        source
            .historical(&job, 1)
            .map(|log| (log.attempts_root, log.attempt_id))
    });
    ready
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert!(matches!(
        other.historical(&other_job, 1),
        Err(AttemptLogState::CacheBusy)
    ));
    let mut newer = crate::pool_service_tests::ended_attempt();
    newer.started_ms = 200;
    crate::pool_service::cache(root.path(), &newer, false).unwrap();
    release.send(()).unwrap();
    let (hist_root, hist_id) = reader.join().unwrap().unwrap();
    let stable = wrq_runner::read_attempt_readonly(&root.path().join("attempts"), "job-1")
        .unwrap()
        .unwrap();
    let historical = wrq_runner::read_attempt_readonly(&hist_root, &hist_id)
        .unwrap()
        .unwrap();
    assert_eq!(stable.started_ms, 200);
    assert_eq!(historical.started_ms, 100);
}

#[test]
fn http_cache_maintenance_removes_old_and_unreferenced_entries_after_readers() {
    use crate::http_attempt_log::{maintain_http_cache, try_cache_lock};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for (id, age) in [
        ("old", 1),
        ("vanished", 95),
        ("held", 1),
        ("young", 95),
        ("boundary", 90),
        ("future", 101),
    ] {
        let entry = root.path().join(id);
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(
            entry.join("cached-at"),
            UnixMillis::from_millis(age).to_utc_text().unwrap(),
        )
        .unwrap();
        std::fs::write(entry.join("snapshot"), "data").unwrap();
    }
    // A fake clock and fake store keep the result independent of wall time and SQLite.
    let referenced = |id: &str| id != "vanished";
    let reader = try_cache_lock().unwrap();
    let held_file = std::fs::File::open(root.path().join("held/snapshot")).unwrap();
    let now = UnixMillis::from_millis(100);
    let max_age = Duration::from_millis(10);
    maintain_http_cache(root.path(), now, max_age, &referenced).unwrap();
    assert!(root.path().join("held/snapshot").exists());
    drop(held_file);
    drop(reader);
    maintain_http_cache(root.path(), now, max_age, &referenced).unwrap();
    assert!(!root.path().join("old").exists());
    assert!(!root.path().join("vanished").exists());
    assert!(!root.path().join("held").exists());
    assert!(root.path().join("young").exists());
    assert!(root.path().join("boundary").exists());
    assert!(root.path().join("future").exists());
}

#[test]
fn http_cache_maintenance_handles_missing_and_invalid_cache() {
    use crate::http_attempt_log::maintain_http_cache;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let now = UnixMillis::from_millis(100);
    let max_age = Duration::from_millis(10);
    let missing = root.path().join("missing");
    maintain_http_cache(&missing, now, max_age, &|_| true).unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "x").unwrap();
    assert!(maintain_http_cache(&file, now, max_age, &|_| true).is_err());
    let cache = root.path().join("cache");
    std::fs::create_dir(&cache).unwrap();
    std::fs::write(cache.join("bad"), "x").unwrap();
    maintain_http_cache(&cache, now, max_age, &|_| false).unwrap();
    assert!(!cache.join("bad").exists());
}

#[test]
fn http_cache_maintenance_uses_recorded_attempts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let cache = root.path().join(crate::http_attempt_log::HTTP_CACHE_DIR);
    let old = root.path().join("http-log-cache/job-1");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("age"), "1").unwrap();
    for id in ["job-1", "job-1-99", "vanished"] {
        let entry = cache.join(id);
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("cached-at"), "1970-01-01T00:00:00.095Z").unwrap();
    }
    crate::http_attempt_log::maintain_state(
        root.path(),
        &coordinator.state,
        UnixMillis::from_millis(100),
        Duration::from_millis(10),
    );
    assert!(cache.join("job-1").exists());
    assert_eq!(std::fs::read_to_string(old.join("age")).unwrap(), "1");
    assert!(!cache.join("job-1-99").exists());
    assert!(!cache.join("vanished").exists());
}

#[test]
fn http_cache_age_setting_rejects_zero_and_invalid_values() {
    use crate::http_attempt_log::cache_max_age;
    let default = Duration::from_secs(604_800);
    assert_eq!(cache_max_age(None).unwrap(), default);
    for invalid in ["0s", "bad", "42"] {
        assert!(cache_max_age(Some(invalid)).is_err(), "accepted {invalid}");
    }
    assert_eq!(cache_max_age(Some("42s")).unwrap(), Duration::from_secs(42));
}

#[test]
fn http_cache_age_environment_rejects_legacy_and_non_unicode_values() {
    use crate::http_attempt_log::configured_max_age;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, process::Command};

    const AGE: &str = "WRQ_HTTP_LOG_CACHE_MAX_AGE";
    const SECONDS: &str = "WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS";
    const SCENARIO: &str = "WRQ_TEST_LOG_CACHE_ENV";
    if let Ok(case) = std::env::var(SCENARIO) {
        let age = configured_max_age();
        match case.as_str() {
            "duration" => assert_eq!(age.unwrap(), Duration::from_secs(90)),
            "legacy" => assert!(age.unwrap_err().to_string().contains(SECONDS)),
            "invalid" => assert!(age.unwrap_err().to_string().contains(AGE)),
            _ => unreachable!(),
        }
        return;
    }
    for (case, key, value) in [
        ("duration", AGE, OsStr::new("90s")),
        ("legacy", SECONDS, OsStr::new("90")),
        ("invalid", AGE, OsStr::from_bytes(&[0xff])),
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env_remove(AGE)
            .env_remove(SECONDS)
            .env(SCENARIO, case)
            .env(key, value)
            .output()
            .unwrap();
        assert!(output.status.success(), "{case}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
    }
}

#[test]
fn http_cache_evicts_oldest_to_respect_count_and_byte_limits() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for (name, time, bytes) in [("old", 1, 4), ("middle", 2, 4), ("new", 3, 4)] {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("snapshot"), vec![b'x'; bytes]).unwrap();
        std::fs::write(
            dir.join("cached-at"),
            UnixMillis::from_millis(time).to_utc_text().unwrap(),
        )
        .unwrap();
    }
    crate::http_attempt_log::prune_http_cache(root.path(), 2, 56).unwrap();
    assert!(!root.path().join("old").exists());
    assert!(root.path().join("middle").exists());
    assert!(root.path().join("new").exists());
    crate::http_attempt_log::prune_http_cache(root.path(), 10, 28).unwrap();
    assert!(!root.path().join("middle").exists());
    assert!(root.path().join("new").exists());
    std::fs::write(root.path().join("orphan"), b"bad").unwrap();
    crate::http_attempt_log::prune_http_cache(root.path(), 1, 28).unwrap();
    assert!(!root.path().join("orphan").exists());
    assert!(root.path().join("new").exists());
    let blocked = root.path().join("not-a-directory");
    std::fs::write(&blocked, b"file").unwrap();
    assert!(crate::http_attempt_log::prune_http_cache(&blocked, 1, 1).is_err());
}

#[test]
fn a_large_recorded_attempt_number_does_not_overflow() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_number = u64::MAX;
    job.attempts.push(wrq_runner::AttemptEnd {
        attempt: 0,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 1,
        started_at: None,
        ended_at: None,
        waited_s: None,
    });
    assert_eq!(
        answer(job, 1, |_| Err(AttemptLogState::Missing), None),
        AttemptLogAnswer::Unavailable {
            reason: "missing or legacy"
        }
    );
}

#[test]
fn an_unreachable_host_without_cache_is_host_unreachable() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    for state in [
        AttemptLogState::Unreachable,
        AttemptLogState::Kept { omitted: false },
    ] {
        assert_eq!(
            answer(&coordinator.state.jobs["job-1"], 1, |_| Err(state), None),
            AttemptLogAnswer::HostUnreachable
        );
    }
}

#[test]
fn capacity_and_busy_states_are_explicit() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(
        answer(job, 1, |_| Err(AttemptLogState::TooLarge), None),
        AttemptLogAnswer::Unavailable {
            reason: "historical log exceeds the HTTP cache limit"
        }
    );
    assert_eq!(
        answer(job, 1, |_| Err(AttemptLogState::CacheBusy), None),
        AttemptLogAnswer::CacheBusy
    );
    assert_eq!(
        answer(job, 1, |_| Err(AttemptLogState::CacheUnavailable), None),
        AttemptLogAnswer::CacheUnavailable
    );
}

#[test]
fn a_missing_attempt_is_unavailable() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    assert_eq!(
        answer(
            &coordinator.state.jobs["job-1"],
            1,
            |_| Err(AttemptLogState::Missing),
            None
        ),
        AttemptLogAnswer::Unavailable {
            reason: "missing or legacy"
        }
    );
}

#[test]
fn an_expired_attempt_carries_the_retention_age() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let policy = crate::historical_log::RetentionPolicy {
        retention_age_secs: 123,
        disk_floor_bytes: 10,
        log_cap_bytes: 20,
    };
    for (policy, age) in [(Some(&policy), Some(123)), (None, None)] {
        assert_eq!(
            answer(
                &coordinator.state.jobs["job-1"],
                1,
                |_| Err(AttemptLogState::Expired),
                policy
            ),
            AttemptLogAnswer::Expired {
                retention_age_s: age
            }
        );
    }
}

#[test]
fn a_stale_cached_snapshot_is_a_window_marked_stale_as_of() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let attempts_root = root.path().join("attempts");
    let result = answer(
        &coordinator.state.jobs["job-1"],
        1,
        |_| {
            Ok(crate::historical_cache::HistoricalLog {
                lease: None,
                attempts_root: attempts_root.clone(),
                attempt_id: "job-1".into(),
                stale_as_of: Some(42),
            })
        },
        None,
    );
    assert_eq!(
        result,
        AttemptLogAnswer::Window {
            attempts_root,
            attempt_id: "job-1".into(),
            stale_as_of: Some(42),
            lease: None,
        }
    );
}

#[test]
fn a_kept_snapshot_is_a_window() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let attempts_root = root.path().join("attempts");
    let result = answer(
        &coordinator.state.jobs["job-1"],
        1,
        |_| {
            Ok(crate::historical_cache::HistoricalLog {
                lease: None,
                attempts_root: attempts_root.clone(),
                attempt_id: "job-1".into(),
                stale_as_of: None,
            })
        },
        None,
    );
    assert_eq!(
        result,
        AttemptLogAnswer::Window {
            attempts_root,
            attempt_id: "job-1".into(),
            stale_as_of: None,
            lease: None,
        }
    );
}

#[test]
fn the_attempt_id_comes_from_the_job_not_the_request() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_number = 2;
    for attempt in 0..2 {
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 10,
            started_at: Some(wrq_core::UnixMillis::from_millis(0)),
            ended_at: Some(wrq_core::UnixMillis::from_millis(10_000)),
            waited_s: Some(5),
        });
    }
    for (number, id) in [(1, "job-1"), (2, "job-1-1"), (3, "job-1-2")] {
        let result = answer(
            job,
            number,
            |derived| {
                assert_eq!(derived, id);
                Err(AttemptLogState::Missing)
            },
            None,
        );
        assert_eq!(
            result,
            AttemptLogAnswer::Unavailable {
                reason: "missing or legacy"
            }
        );
    }
}

#[test]
fn an_unrecorded_earlier_attempt_is_unknown_but_current_remains_valid() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_number = 2;
    assert_eq!(
        answer(job, 2, |_| panic!("missing row must not be read"), None),
        AttemptLogAnswer::UnknownAttempt
    );
    assert_eq!(
        answer(
            job,
            3,
            |id| {
                assert_eq!(id, "job-1-2");
                Err(AttemptLogState::Missing)
            },
            None
        ),
        AttemptLogAnswer::Unavailable {
            reason: "missing or legacy"
        }
    );
}

#[test]
fn an_unknown_attempt_number_is_unknown() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = &coordinator.state.jobs["job-1"];
    for number in [0, 2] {
        assert_eq!(
            answer(
                job,
                number,
                |_| panic!("unknown attempt must not be read"),
                None
            ),
            AttemptLogAnswer::UnknownAttempt
        );
    }
}
