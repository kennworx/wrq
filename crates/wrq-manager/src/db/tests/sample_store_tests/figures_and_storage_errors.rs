// r[verify sched.history-key]
#[test]
fn last_figures_filter_and_order_eligible_attempts() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let key = crate::run_figures::FiguresKey::Container {
        project: "p".into(),
        job: "j".into(),
    };
    let other = crate::run_figures::FiguresKey::Container {
        project: "p".into(),
        job: "other".into(),
    };
    let mut figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
    for (n, outcome) in [
        (1_u32, "passed"),
        (2, "cancelled"),
        (3, "failed"),
        (4, "oom"),
        (5, "timeout"),
        (6, "error"),
    ] {
        figures.cpu_p90 = f64::from(n);
        figures.contended_share = match n {
            1 => Some(0.1),
            3 => Some(0.2),
            _ => None,
        };
        store
            .save_figures(
                "job",
                u64::from(n),
                Some(&key),
                outcome,
                u64::from(n),
                &figures,
            )
            .unwrap();
    }
    store
        .save_figures("other", 0, Some(&other), "passed", 100, &figures)
        .unwrap();
    let result = store.last_figures(&key, 2).unwrap();
    assert_eq!(
        result.iter().map(|f| f.cpu_p90).collect::<Vec<_>>(),
        vec![4.0, 3.0]
    );
    let all = store.last_figures(&key, 10).unwrap();
    assert_eq!(
        all.iter().map(|f| f.cpu_p90).collect::<Vec<_>>(),
        vec![4.0, 3.0, 1.0]
    );
    assert_eq!(store.last_figures(&key, 0).unwrap(), []);
    assert_eq!(
        store
            .last_figures(
                &crate::run_figures::FiguresKey::Container {
                    project: "missing".into(),
                    job: "j".into()
                },
                10
            )
            .unwrap(),
        []
    );
    let quiet = store.figures_below_contention(&key, 1, Some(0.2)).unwrap();
    assert_eq!(quiet.iter().map(|f| f.cpu_p90).collect::<Vec<_>>(), [1.0]);
    store.0.execute("DROP TABLE run_figures", []).unwrap();
    store.last_figures(&key, 1).unwrap_err();
}

#[test]
fn last_attempts_returns_eligible_identities_in_order() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let key = crate::run_figures::FiguresKey::Container {
        project: "p".into(),
        job: "j".into(),
    };
    let other = crate::run_figures::FiguresKey::Container {
        project: "p".into(),
        job: "other".into(),
    };
    let figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
    for (number, outcome) in [
        (1, "passed"),
        (2, "cancelled"),
        (3, "failed"),
        (4, "oom"),
        (5, "timeout"),
        (6, "error"),
    ] {
        store
            .save_figures("job", number, Some(&key), outcome, number * 100, &figures)
            .unwrap();
    }
    store
        .save_figures("other", 0, Some(&other), "passed", 900, &figures)
        .unwrap();
    let attempts = store.last_attempts(&key, 2).unwrap();
    assert_eq!(
        attempts
            .iter()
            .map(|a| (a.job.as_str(), a.attempt, a.ended_ms))
            .collect::<Vec<_>>(),
        vec![("job", 4, 400), ("job", 3, 300)]
    );
    assert_eq!(
        store
            .last_attempts(&key, 10)
            .unwrap()
            .iter()
            .map(|a| a.attempt)
            .collect::<Vec<_>>(),
        vec![4, 3, 1]
    );
    assert!(store.last_attempts(&key, 0).unwrap().is_empty());
    let missing = crate::run_figures::FiguresKey::Container {
        project: "missing".into(),
        job: "j".into(),
    };
    assert!(store.last_attempts(&missing, 10).unwrap().is_empty());
    let reading = sample("one", None);
    store.write(&reading).unwrap();
    let id = store.containers(&attempts[0].job).unwrap();
    assert_eq!(store.read(&id[0], 0, 200).unwrap(), vec![reading]);
    store.0.execute("DROP TABLE run_figures", []).unwrap();
    assert!(store.last_attempts(&key, 10).is_err());
}

#[test]
fn attempt_lookup_distinguishes_invalid_keys_and_broken_storage_from_absence() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let error = store.attempt_figures("job", u64::MAX).unwrap_err();
    assert!(error.is::<std::num::TryFromIntError>());

    store.0.execute_batch("DROP TABLE run_figures").unwrap();
    let error = store.attempt_figures("job", 1).unwrap_err();
    assert!(
        error.to_string().contains("no such table: run_figures"),
        "{error}"
    );
}

#[test]
fn stored_attempt_figures_are_keyed_by_attempt() {
    use crate::run_figures::FiguresKey;
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
    figures.memory_peak = u64::MAX;
    let key = FiguresKey::NamedCi {
        forge_name: "company-forge".into(),
        repo_id: u64::MAX,
        workflow: "workflow".into(),
        job: "j".into(),
    };
    let other = FiguresKey::Ci {
        repo_id: u64::MAX,
        workflow: "workflow".into(),
        job: "j".into(),
    };
    store
        .save_figures("job", 0, Some(&key), "passed", 100, &figures)
        .unwrap();
    assert_eq!(
        store.attempt_figures("job", 0).unwrap(),
        Some(figures.clone())
    );
    assert_eq!(store.attempt_figures("job", 1).unwrap(), None);
    assert_eq!(store.last_figures(&key, 10).unwrap(), [figures.clone()]);
    assert!(store.last_figures(&other, 10).unwrap().is_empty());
    store
        .save_figures("job", 1, None, "cancelled", 200, &figures)
        .unwrap();
    assert_eq!(store.attempt_figures("job", 1).unwrap(), Some(figures));
}

#[test]
fn containers_of_one_job_are_separate() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let first = sample("one", None);
    let second = sample("two", None);
    store.write(&first).unwrap();
    store.write(&second).unwrap();
    assert_eq!(store.read(&first.container, 0, 200).unwrap(), vec![first]);
    assert_eq!(store.read(&second.container, 0, 200).unwrap(), vec![second]);
}

// r[verify storage.sample-commit]
#[test]
fn batch_is_durable_and_atomic_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("samples.sqlite");
    let first = sample("one", None);
    let second = sample("two", Some(42));
    {
        let store = SqliteSampleStore::open(&path).unwrap();
        store.write_batch(&[first.clone(), second.clone()]).unwrap();
    }
    let store = SqliteSampleStore::open(&path).unwrap();
    assert_eq!(
        store.read(&first.container, 0, 200).unwrap(),
        vec![first.clone()]
    );
    assert_eq!(store.read(&second.container, 0, 200).unwrap(), vec![second]);
    let mut invalid = first.clone();
    invalid.memory_usage = u64::MAX;
    let mut extra = first.clone();
    extra.ts_ms = 101;
    assert!(store.write_batch(&[extra.clone(), invalid]).is_err());
    store.0.execute_batch("CREATE TRIGGER reject_second BEFORE INSERT ON samples WHEN NEW.ts_ms = 102 BEGIN SELECT RAISE(ABORT, 'rejected'); END;").unwrap();
    let mut rejected = first.clone();
    rejected.ts_ms = 102;
    assert!(store.write_batch(&[extra, rejected]).is_err());
    drop(store);
    let reopened = SqliteSampleStore::open(&path).unwrap();
    assert_eq!(
        reopened.read(&first.container, 0, 200).unwrap(),
        vec![first]
    );
}

#[test]
fn missing_table_fails_reads_and_writes() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    store.0.execute("DROP TABLE samples", []).unwrap();
    let value = sample("one", None);
    assert!(store.write(&value).is_err());
    assert!(store.read(&value.container, 0, 200).is_err());
    store.window_totals(0, 200).unwrap_err();
}

#[test]
fn negative_counter_is_rejected_on_read() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let value = sample("one", None);
    store.write(&value).unwrap();
    store
        .0
        .execute("UPDATE samples SET memory_usage = -1", [])
        .unwrap();
    assert!(store.read(&value.container, 0, 200).is_err());
}

#[test]
fn out_of_range_counters_are_rejected_on_write() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut value = sample("one", None);
    value.memory_usage = u64::MAX;
    assert!(store.write(&value).is_err());
    value.memory_usage = 0;
    value.final_cpu_usec = Some(u64::MAX);
    assert!(store.write(&value).is_err());
}

#[test]
fn nullable_final_total_round_trips() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let first = sample("one", None);
    let mut second = sample("one", Some(123));
    second.ts_ms = 101;
    store.write(&first).unwrap();
    store.write(&second).unwrap();
    assert_eq!(
        store.read(&first.container, 0, 200).unwrap(),
        vec![first, second]
    );
}
