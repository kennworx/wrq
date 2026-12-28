#[test]
fn container_cpus_remain_declared_after_config_reload() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["job-1"],
        &after.jobs["job-1"]
    ));
    let compact = after.jobs["job-1"].as_ref().as_ref().unwrap();
    let (_, cpus, workers, _, _, _) = crate::jobs::list_config_figures(&after, compact);
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(serde_json::json!(cpus), old["cpus"]);
    assert_eq!(workers, None);
}

#[test]
fn queued_model_cpus_and_workers_follow_config_reload() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.id = "model".into();
    model.name = "model".into();
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    let mut quint = model.clone();
    quint.id = "quint".into();
    quint.name = "q".into();
    quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    coordinator.state.jobs.insert(quint.id.clone(), quint);
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in ["model", "quint"] {
        assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
        let compact = after.jobs[id].as_ref().as_ref().unwrap();
        let (_, cpus, workers, _, _, _) = crate::jobs::list_config_figures(&after, compact);
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        assert_ne!(cpus, before.jobs[id].as_ref().as_ref().unwrap().cpus);
        assert_eq!(serde_json::json!(cpus), old["cpus"], "{id}");
        assert_eq!(serde_json::json!(workers), old["workers"], "{id}");
    }
}

#[test]
fn model_cpus_with_overrides_and_pool_match_old_view() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.name = "model".into();
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    for id in [
        "ordinary",
        "running",
        "attempted",
        "admitted",
        "resumed",
        "checkpointed",
    ] {
        let mut job = model.clone();
        job.id = id.into();
        match id {
            "running" => job.phase = wrq_runner::Phase::Running,
            "attempted" => {
                job.attempt = Some(crate::AttemptStatus::from(
                    &crate::level_facts_tests::attempt_after(id, 0, &[]),
                ));
            }
            "admitted" => {
                job.admitted = Some(crate::Admitted {
                    cpu_rounded_from: None,
                    cpu_rounding: None,
                    cpus: 3,
                    pool_size: None,
                    pool_lent: false,
                    memory_mib: 1000,
                    cap_secs: Some(42),
                    disk_cap_mib: None,
                });
            }
            "resumed" => job.resume = Some(crate::Resume::default()),
            "checkpointed" => {
                job.checkpoint = Some(wrq_runner::Checkpoint {
                    attempt: "a".into(),
                    recovery: wrq_runner::Recovery {
                        cpus: 1,
                        fingerprint: Some(55),
                    },
                });
            }
            _ => {}
        }
        coordinator.state.jobs.insert(id.into(), job);
    }
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in [
        "running",
        "attempted",
        "admitted",
        "resumed",
        "checkpointed",
    ] {
        assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
        let compact = after.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        let (_, cpus, workers, _, _, _) = crate::jobs::list_config_figures(&after, compact);
        assert_eq!(serde_json::json!(cpus), old["cpus"], "{id}");
        assert_eq!(serde_json::json!(workers), old["workers"], "{id}");
    }
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let pool = cache.publish(&mut coordinator.state, "fixture");
    let compact = pool.jobs["ordinary"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["ordinary"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&pool, compact).1),
        old["cpus"]
    );
}

#[test]
fn queued_container_memory_follows_reload_without_changing_cached_fields() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let original = before.jobs["job-1"].as_ref().as_ref().unwrap();
    let original_record = serde_json::to_value(original).unwrap();
    assert_eq!(crate::jobs::list_config_figures(&before, original).0, 0.125);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["job-1"],
        &after.jobs["job-1"]
    ));
    let record = after.jobs["job-1"].as_ref().as_ref().unwrap();
    assert_eq!(serde_json::to_value(record).unwrap(), original_record);
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        crate::jobs::list_config_figures(&after, record).0,
        0.015_625
    );
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&after, record).0),
        old["mem_gib"]
    );
}

#[test]
fn container_memory_step_keeps_other_kinds_and_started_jobs_cached() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    let mut model = base.clone();
    model.id = "model".into();
    model.name = "model".into();
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut quint = base.clone();
    quint.id = "quint".into();
    quint.name = "q".into();
    quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    // A legacy record can have a model job file without a TLA input.
    quint.tla = None;
    coordinator.state.jobs.insert(quint.id.clone(), quint);
    let mut running = base.clone();
    running.id = "running".into();
    running.phase = wrq_runner::Phase::Running;
    coordinator.state.jobs.insert(running.id.clone(), running);
    let mut attempted = base;
    attempted.id = "attempted".into();
    attempted.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("attempted", 0, &[]),
    ));
    coordinator
        .state
        .jobs
        .insert(attempted.id.clone(), attempted);
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='16GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'\n[sizes.small]\ncpus=2\nmemory='2GiB'\ntime_cap='3m'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in ["model", "quint", "running", "attempted"] {
        assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
        let record = after.jobs[id].as_ref().as_ref().unwrap();
        let expected = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap()["mem_gib"]
            .clone();
        assert_eq!(
            serde_json::json!(crate::jobs::list_config_figures(&after, record).0),
            expected,
            "{id}"
        );
    }
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let pool = cache.publish(&mut coordinator.state, "fixture");
    let record = pool.jobs["job-1"].as_ref().as_ref().unwrap();
    assert_eq!(crate::jobs::list_config_figures(&pool, record).0, 0.125);
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&pool, record).5),
        old["memory_note"]
    );
}
