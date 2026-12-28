#[cfg(target_os = "linux")]
#[test]
fn full_job_snapshot_is_small_and_isolated_from_mutation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 3000, (60, 120));
    let before = crate::allocation_tests::start();
    let snapshot = coordinator.state.jobs.snapshot();
    let used = before.finish();
    coordinator.state.jobs.get_mut("ended-0").unwrap().phase = wrq_runner::Phase::Running;
    assert_eq!(snapshot["ended-0"].phase, wrq_runner::Phase::Ended);
    eprintln!("full job snapshot: {used} bytes");
    assert!(used <= 5 * 1024 * 1024, "snapshot added {used} bytes");
}

#[test]
fn shared_jobs_stay_unchanged_for_every_mutation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let original = coordinator.state.jobs;
    let expected = serde_json::to_value(&original).unwrap();
    for mutate in 0..6 {
        let mut jobs = original.clone();
        let snapshot = jobs.snapshot();
        match mutate {
            0 => jobs.get_mut("job-1").unwrap().name = "changed".into(),
            1 => jobs.values_mut().next().unwrap().name = "changed".into(),
            2 => jobs.iter_mut().next().unwrap().1.name = "changed".into(),
            3 => jobs.retain(|_, job| {
                job.name = "changed".into();
                true
            }),
            4 => {
                std::sync::Arc::make_mut(
                    jobs.entry("job-1".into())
                        .or_insert_with(|| std::sync::Arc::new(original["job-1"].clone())),
                )
                .name = "changed".into()
            }
            _ => {
                for (_, job) in &mut jobs {
                    job.name = "changed".into();
                }
            }
        }
        assert_eq!(serde_json::to_value(snapshot).unwrap(), expected);
        assert_ne!(jobs["job-1"].name, original["job-1"].name);
    }
}

#[test]
fn all_mutable_accessors_mark_dirty() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let jobs = &mut coordinator.state.jobs;
    let _initial = jobs.take_dirty();
    assert!(jobs.get_mut("missing").is_none());
    assert!(jobs.remove("missing").is_none());
    assert!(jobs.take_dirty().is_empty());
    let _ = jobs.get_mut("job-1");
    assert!(jobs.take_dirty().contains("job-1"));
    drop(jobs.values_mut());
    assert_eq!(jobs.take_dirty().len(), jobs.len());
    drop(jobs.iter_mut());
    assert_eq!(jobs.take_dirty().len(), jobs.len());
    drop((&mut *jobs).into_iter());
    assert_eq!(jobs.take_dirty().len(), jobs.len());
    jobs.retain(|_, _| true);
    assert_eq!(jobs.take_dirty().len(), jobs.len());
    let job = jobs["job-1"].clone();
    jobs.insert("job-1".into(), job);
    assert!(jobs.take_dirty().contains("job-1"));
    let _entry = jobs.entry("job-1".into());
    assert!(jobs.take_dirty().contains("job-1"));
    let _entry = jobs.entry("absent".into());
    assert!(jobs.take_dirty().contains("absent"));
    let before_for_clear = jobs.remove("job-1").unwrap();
    assert!(jobs.take_dirty().contains("job-1"));
    jobs.insert("job-2".into(), before_for_clear);
    let _ = jobs.take_dirty();
    jobs.clear();
    assert!(jobs.take_dirty().contains("job-2"));
}

#[test]
fn job_storage_preserves_the_json_map() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let jobs = &coordinator.state.jobs;
    let encoded = serde_json::to_value(jobs).unwrap();
    assert_eq!(encoded, serde_json::to_value(&**jobs).unwrap());
    let decoded: crate::Jobs = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), encoded);
}
