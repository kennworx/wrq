use crate::historical_cache::{
    historical_log, read_meta, write_meta, CacheMeta, Remote, RunnerCheck, Unreachable,
};
use crate::historical_log::HistoricalLog;

struct FakeCheck;
struct ExpiredCheck;
struct MissingCheck;
struct OfflineCheck;
struct CountingCheck(std::cell::Cell<u32>);

impl RunnerCheck for CountingCheck {
    fn check(&self, _host: &str, _attempt_id: &str) -> Result<Remote, Unreachable> {
        self.0.set(self.0.get() + 1);
        Ok(Remote::Kept)
    }
    fn fetch(&self, _host: &str, _attempt_id: &str) -> Result<wrq_runner::Attempt, Unreachable> {
        Ok(crate::pool_service_tests::ended_attempt())
    }
}

impl RunnerCheck for OfflineCheck {
    fn check(&self, _host: &str, _attempt_id: &str) -> Result<Remote, Unreachable> {
        Err(Unreachable)
    }
}

impl RunnerCheck for MissingCheck {
    fn check(&self, _host: &str, _attempt_id: &str) -> Result<Remote, Unreachable> {
        Ok(Remote::Missing)
    }
}

impl RunnerCheck for ExpiredCheck {
    fn check(&self, _host: &str, _attempt_id: &str) -> Result<Remote, Unreachable> {
        Ok(Remote::Expired)
    }
}

impl RunnerCheck for FakeCheck {
    fn check(&self, _host: &str, _attempt_id: &str) -> Result<Remote, Unreachable> {
        Ok(Remote::Kept)
    }
    fn fetch(&self, _host: &str, _attempt_id: &str) -> Result<wrq_runner::Attempt, Unreachable> {
        Ok(crate::pool_service_tests::ended_attempt())
    }
}

fn job(dir: &std::path::Path) -> crate::Job {
    let mut coordinator = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::coordinator_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.attempt_number = 1;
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
    job.clone()
}

#[test]
fn snapshot_larger_than_the_http_limit_is_never_written() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let result =
        crate::historical_cache::historical_log_limited(dir.path(), &FakeCheck, 100, &job, 0, 1);
    assert!(matches!(result, Err(HistoricalLog::TooLarge)));
    assert!(wrq_runner::attempt_version_readonly(&dir.path().join("attempts"), "job-1").is_none());
}

#[test]
fn an_unknown_attempt_number_is_an_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    historical_log(dir.path(), &FakeCheck, 100, &job(dir.path()), 5).unwrap_err();
}

#[test]
fn a_kept_historical_snapshot_is_served_and_its_verified_time_updated() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let attempt = crate::pool_service_tests::ended_attempt();
    crate::pool_service::cache(dir.path(), &attempt, false).unwrap();
    let result = historical_log(dir.path(), &FakeCheck, 1234, &job, 0).unwrap();
    assert_eq!(result.attempts_root, dir.path().join("attempts"));
    assert_eq!(result.attempt_id, "job-1");
    assert_eq!(result.stale_as_of, None);
    assert_eq!(
        read_meta(&dir.path().join("attempts"), "job-1")
            .unwrap()
            .verified_at_ms,
        1234
    );
}

#[test]
fn an_expired_marker_deletes_the_cached_snapshot() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    crate::pool_service::cache(
        dir.path(),
        &crate::pool_service_tests::ended_attempt(),
        false,
    )
    .unwrap();
    assert_eq!(
        historical_log(dir.path(), &ExpiredCheck, 1234, &job, 0),
        Err(HistoricalLog::Expired)
    );
    assert!(wrq_runner::attempt_version_readonly(&dir.path().join("attempts"), "job-1").is_none());
}

#[test]
fn a_missing_file_without_marker_deletes_the_cache() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    crate::pool_service::cache(
        dir.path(),
        &crate::pool_service_tests::ended_attempt(),
        false,
    )
    .unwrap();
    assert_eq!(
        historical_log(dir.path(), &MissingCheck, 1234, &job, 0),
        Err(HistoricalLog::Missing)
    );
    assert!(wrq_runner::attempt_version_readonly(&dir.path().join("attempts"), "job-1").is_none());
}

#[test]
fn an_unreachable_runner_serves_the_cache_marked_stale_as_of() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    crate::pool_service::cache(
        dir.path(),
        &crate::pool_service_tests::ended_attempt(),
        false,
    )
    .unwrap();
    historical_log(dir.path(), &FakeCheck, 1234, &job, 0).unwrap();
    let result = historical_log(dir.path(), &OfflineCheck, 100_000, &job, 0).unwrap();
    assert_eq!(result.stale_as_of, Some(1234));
}

#[test]
fn an_unreachable_runner_without_a_cache_is_host_unreachable() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    assert_eq!(
        historical_log(dir.path(), &OfflineCheck, 1234, &job, 0),
        Err(HistoricalLog::Unreachable)
    );
}

#[test]
fn reused_verification_is_always_marked_stale() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    historical_log(dir.path(), &FakeCheck, 1000, &job, 0).unwrap();
    let result = historical_log(dir.path(), &ExpiredCheck, 1001, &job, 0).unwrap();
    assert_eq!(result.stale_as_of, Some(1000));
    let result = historical_log(dir.path(), &OfflineCheck, 1002, &job, 0).unwrap();
    assert_eq!(result.stale_as_of, Some(1000));
}

#[test]
fn verification_refreshes_an_existing_older_snapshot() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let mut old = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    old["next_log_sequence"] = 5.into();
    crate::pool_service::cache(dir.path(), &serde_json::from_value(old).unwrap(), false).unwrap();
    write_meta(
        &dir.path().join("attempts"),
        "job-1",
        &CacheMeta {
            verified_at_ms: 1,
            host: "0".into(),
            state: HistoricalLog::Kept { omitted: true },
        },
    )
    .unwrap();
    let result = historical_log(dir.path(), &FakeCheck, 60_001, &job, 0).unwrap();
    let fetched = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&result.attempts_root, &result.attempt_id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(fetched["next_log_sequence"], 0);
}

#[test]
fn validation_is_reused_within_sixty_seconds() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    crate::pool_service::cache(
        dir.path(),
        &crate::pool_service_tests::ended_attempt(),
        false,
    )
    .unwrap();
    let check = CountingCheck(std::cell::Cell::new(0));
    historical_log(dir.path(), &check, 1000, &job, 0).unwrap();
    historical_log(dir.path(), &check, 60_999, &job, 0).unwrap();
    assert_eq!(check.0.get(), 1);
    historical_log(dir.path(), &check, 61_000, &job, 0).unwrap();
    assert_eq!(check.0.get(), 2);
}

#[test]
fn the_first_fetch_writes_the_snapshot_and_its_metadata() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let result = historical_log(dir.path(), &FakeCheck, 1234, &job, 0).unwrap();
    assert!(
        wrq_runner::attempt_version_readonly(&result.attempts_root, &result.attempt_id).is_some()
    );
    assert_eq!(
        read_meta(&dir.path().join("attempts"), "job-1")
            .unwrap()
            .verified_at_ms,
        1234
    );
}

#[test]
fn an_expired_answer_deletes_the_snapshot_and_its_metadata() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    historical_log(dir.path(), &FakeCheck, 1000, &job, 0).unwrap();
    assert_eq!(
        historical_log(dir.path(), &ExpiredCheck, 61_000, &job, 0),
        Err(HistoricalLog::Expired)
    );
    assert!(read_meta(&dir.path().join("attempts"), "job-1").is_none());
    assert!(wrq_runner::attempt_version_readonly(&dir.path().join("attempts"), "job-1").is_none());
}

#[test]
fn two_concurrent_reads_validate_once() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    };
    struct Concurrent(AtomicUsize);
    impl RunnerCheck for Concurrent {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Remote::Kept)
        }
        fn fetch(&self, _: &str, _: &str) -> Result<wrq_runner::Attempt, Unreachable> {
            Ok(crate::pool_service_tests::ended_attempt())
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let check = Arc::new(Concurrent(AtomicUsize::new(0)));
    let barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let check = Arc::clone(&check);
            let barrier = Arc::clone(&barrier);
            let job = &job;
            let dir = dir.path();
            scope.spawn(move || {
                barrier.wait();
                historical_log(dir, &*check, 1234, job, 0).unwrap();
            });
        }
    });
    assert_eq!(check.0.load(Ordering::SeqCst), 1);
}

#[test]
fn an_attempt_that_expires_between_check_and_fetch_is_classified_not_unreachable() {
    struct Evicted(std::cell::Cell<u32>, fn() -> Remote);
    impl RunnerCheck for Evicted {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            let n = self.0.get();
            self.0.set(n + 1);
            Ok(if n == 0 { Remote::Kept } else { (self.1)() })
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    for (remote, state) in [
        (|| Remote::Expired, HistoricalLog::Expired),
        (|| Remote::Missing, HistoricalLog::Missing),
        (|| Remote::Kept, HistoricalLog::Unreachable),
    ] as [(fn() -> Remote, HistoricalLog); 3]
    {
        assert_eq!(
            historical_log(
                dir.path(),
                &Evicted(std::cell::Cell::new(0), remote),
                1234,
                &job,
                0
            ),
            Err(state)
        );
    }
}

#[test]
fn repeated_reads_while_the_runner_is_unreachable_make_one_transport_call_per_minute() {
    struct Offline(std::cell::Cell<u32>);
    impl RunnerCheck for Offline {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            self.0.set(self.0.get() + 1);
            Err(Unreachable)
        }
    }
    for cached in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let job = job(dir.path());
        if cached {
            historical_log(dir.path(), &FakeCheck, 1, &job, 0).unwrap();
        }
        let check = Offline(std::cell::Cell::new(0));
        for now in [100_000, 100_001, 159_999, 160_000] {
            let result = historical_log(dir.path(), &check, now, &job, 0);
            if cached {
                assert_eq!(result.unwrap().stale_as_of, Some(1));
            } else {
                assert_eq!(result.unwrap_err(), HistoricalLog::Unreachable);
            }
        }
        assert_eq!(check.0.get(), 2);
    }
}

#[test]
fn failed_refresh_serves_previous_snapshot_as_stale() {
    struct FailedFetch;
    impl RunnerCheck for FailedFetch {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            Ok(Remote::Kept)
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    historical_log(dir.path(), &FakeCheck, 1000, &job, 0).unwrap();
    let result = historical_log(dir.path(), &FailedFetch, 61_000, &job, 0).unwrap();
    assert_eq!(result.stale_as_of, Some(1000));
}

#[test]
fn expiration_during_refresh_discards_an_older_cache() {
    struct Evicted(std::cell::Cell<bool>);
    impl RunnerCheck for Evicted {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            Ok(if self.0.replace(true) {
                Remote::Expired
            } else {
                Remote::Kept
            })
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    historical_log(dir.path(), &FakeCheck, 1000, &job, 0).unwrap();
    assert_eq!(
        historical_log(
            dir.path(),
            &Evicted(std::cell::Cell::new(false)),
            61_000,
            &job,
            0
        )
        .unwrap_err(),
        HistoricalLog::Expired
    );
    assert!(wrq_runner::attempt_version_readonly(&dir.path().join("attempts"), "job-1").is_none());
    assert!(read_meta(&dir.path().join("attempts"), "job-1").is_none());
}

#[test]
fn the_recheck_after_a_failed_first_fetch_is_not_throttled() {
    struct Evicted(std::cell::Cell<u32>);
    impl RunnerCheck for Evicted {
        fn check(&self, _: &str, _: &str) -> Result<Remote, Unreachable> {
            let count = self.0.get();
            self.0.set(count + 1);
            Ok(if count == 0 {
                Remote::Kept
            } else {
                Remote::Expired
            })
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let job = job(dir.path());
    let check = Evicted(std::cell::Cell::new(0));
    assert_eq!(
        historical_log(dir.path(), &check, 100, &job, 0).unwrap_err(),
        HistoricalLog::Expired
    );
    assert_eq!(check.0.get(), 2);
}

#[test]
fn runner_marker_check_distinguishes_kept_expired_and_missing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Missing
    );
    let attempts = dir.path().join("attempts");
    wrq_runner::save_attempt_to_db(&attempts, &crate::pool_service_tests::ended_attempt()).unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Kept
    );
    std::fs::create_dir_all(dir.path().join("attempts/expired")).unwrap();
    std::fs::write(dir.path().join("attempts/expired/job-1"), b"").unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Expired
    );
    wrq_runner::delete_attempt_from_db(&attempts, "job-1").unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Expired
    );
    crate::runner_service::check_log(dir.path(), "../outside").unwrap_err();
}

#[test]
fn transport_adapter_checks_and_fetches_from_the_owning_host() {
    struct Client(&'static str);
    impl crate::runner_transport::RunnerClient for Client {
        fn call(
            &self,
            request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            Ok(crate::runner_transport::RunnerReply {
                host: Some(self.0.into()),
                log_state: (request.verb == "runner-log-check").then_some(Remote::Kept),
                attempt: (request.verb == "runner-recover")
                    .then(crate::pool_service_tests::ended_attempt),
                ..Default::default()
            })
        }
    }
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert("0".into(), std::sync::Arc::new(Client("0")));
    let adapter = crate::historical_cache::TransportCheck(&remotes, false);
    assert_eq!(adapter.check("0", "job-1"), Ok(Remote::Kept));
    assert_eq!(adapter.fetch("0", "job-1").unwrap().id, "job-1");
    assert_eq!(adapter.check("absent", "job-1"), Err(Unreachable));
    remotes.insert("0".into(), std::sync::Arc::new(Client("wrong")));
    let adapter = crate::historical_cache::TransportCheck(&remotes, false);
    assert_eq!(adapter.check("0", "job-1"), Err(Unreachable));
    assert_eq!(adapter.fetch("0", "job-1"), Err(Unreachable));
}

#[test]
fn transport_adapter_rejects_legacy_incomplete_and_mismatched_replies() {
    struct Client(u8);
    impl crate::runner_transport::RunnerClient for Client {
        fn call(
            &self,
            _: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            if self.0 == 0 {
                anyhow::bail!("runner unavailable");
            }
            let mut attempt = crate::pool_service_tests::ended_attempt();
            if self.0 == 3 {
                attempt.id = "other".into();
            }
            if self.0 == 4 {
                attempt.host = "other".into();
            }
            Ok(crate::runner_transport::RunnerReply {
                host: Some("0".into()),
                attempt: (self.0 != 1).then_some(attempt),
                expired: self.0 == 2,
                ..Default::default()
            })
        }
    }
    for mode in 0..5 {
        let mut remotes = crate::runner_transport::Runners::new();
        remotes.insert("0".into(), std::sync::Arc::new(Client(mode)));
        let adapter = crate::historical_cache::TransportCheck(&remotes, false);
        assert_eq!(adapter.check("0", "job-1"), Err(Unreachable));
        assert_eq!(adapter.fetch("0", "job-1"), Err(Unreachable));
    }
}

#[test]
fn expiration_between_marker_and_snapshot_checks_is_not_missing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut checks = Vec::new();
    let result = crate::runner_service::check_log_with(dir.path(), "job-1", |path| {
        checks.push(path.to_path_buf());
        Ok(checks.len() == 2)
    })
    .unwrap();
    assert_eq!(result, Remote::Expired);
    assert_eq!(
        checks,
        [
            dir.path().join("attempts/expired/job-1"),
            dir.path().join("attempts/expired/job-1"),
        ]
    );
}

#[test]
fn the_runner_answers_kept_for_a_retained_attempt() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    wrq_runner::save_attempt_to_db(
        &dir.path().join("attempts"),
        &crate::pool_service_tests::ended_attempt(),
    )
    .unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Kept
    );
}

#[test]
fn the_runner_answers_expired_when_the_marker_exists() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir_all(dir.path().join("attempts/expired")).unwrap();
    std::fs::write(dir.path().join("attempts/expired/job-1"), b"").unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Expired
    );
}

#[test]
fn the_runner_answers_missing_for_an_unknown_attempt() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        crate::runner_service::check_log(dir.path(), "job-1").unwrap(),
        Remote::Missing
    );
}

struct AdapterReply {
    host: &'static str,
    state: Option<Remote>,
    unsupported: bool,
}
impl crate::runner_transport::RunnerClient for AdapterReply {
    fn call(
        &self,
        _: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        if self.unsupported {
            anyhow::bail!("unknown runner verb");
        }
        let state = self.state.as_ref().map(|state| match state {
            Remote::Kept => Remote::Kept,
            Remote::Expired => Remote::Expired,
            Remote::Missing => Remote::Missing,
        });
        Ok(crate::runner_transport::RunnerReply {
            host: Some(self.host.into()),
            log_state: state,
            ..Default::default()
        })
    }
}

#[test]
fn an_older_runner_without_the_operation_is_unreachable_not_expired() {
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(AdapterReply {
            host: "0",
            state: None,
            unsupported: true,
        }),
    );
    assert_eq!(
        crate::historical_cache::TransportCheck(&remotes, false).check("0", "job-1"),
        Err(Unreachable)
    );
}

#[test]
fn the_adapter_maps_each_answer_to_a_remote() {
    for (state, expected) in [
        (Remote::Kept, Remote::Kept),
        (Remote::Expired, Remote::Expired),
        (Remote::Missing, Remote::Missing),
    ] {
        let mut remotes = crate::runner_transport::Runners::new();
        remotes.insert(
            "0".into(),
            std::sync::Arc::new(AdapterReply {
                host: "0",
                state: Some(state),
                unsupported: false,
            }),
        );
        assert_eq!(
            crate::historical_cache::TransportCheck(&remotes, false).check("0", "job-1"),
            Ok(expected)
        );
    }
}

#[test]
fn the_runner_reply_for_another_host_is_refused() {
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert(
        "0".into(),
        std::sync::Arc::new(AdapterReply {
            host: "other",
            state: Some(Remote::Kept),
            unsupported: false,
        }),
    );
    assert_eq!(
        crate::historical_cache::TransportCheck(&remotes, false).check("0", "job-1"),
        Err(Unreachable)
    );
}

#[test]
fn fake_runner_checks_a_historical_attempt() {
    assert_eq!(FakeCheck.check("host-a", "job-1"), Ok(Remote::Kept));
}

#[test]
fn a_restart_keeps_the_cache_metadata() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let expected = CacheMeta {
        verified_at_ms: 1234,
        host: "host-a".into(),
        state: HistoricalLog::Kept { omitted: true },
    };
    write_meta(dir.path(), "job-1", &expected).unwrap();
    let actual = read_meta(dir.path(), "job-1").unwrap();
    assert_eq!(actual, expected);
}
