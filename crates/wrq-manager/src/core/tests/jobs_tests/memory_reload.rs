#[test]
fn container_memory_note_follows_reload_without_dirtying_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut other = coordinator.state.jobs["job-1"].clone();
    other.id = "other".into();
    other.job_file = other.job_file.replace("128MiB", "32MiB");
    other.phase = wrq_runner::Phase::Ended;
    coordinator.state.jobs.insert(other.id.clone(), other);
    let mut started = coordinator.state.jobs["job-1"].clone();
    started.id = "started".into();
    started.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("started", 0, &[]),
    ));
    coordinator.state.jobs.insert(started.id.clone(), started);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='64MiB'").unwrap();
    coordinator.state.ledger.reload(config);
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    for id in ["job-1", "other", "started"] {
        let compact = before.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::json!(crate::jobs::list_config_figures(&before, compact).5),
            old["memory_note"]
        );
    }
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in ["job-1", "other", "started"] {
        assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
        let compact = after.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::json!(crate::jobs::list_config_figures(&after, compact).5),
            old["memory_note"],
            "{id}"
        );
    }
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='256MiB'").unwrap();
    coordinator.state.ledger.reload(config);
    let uncapped = cache.publish(&mut coordinator.state, "fixture");
    let compact = uncapped.jobs["job-1"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&uncapped, compact).5),
        old["memory_note"]
    );
}

#[test]
fn model_memory_and_cap_follow_pool_reload() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.name = "model".into();
    model.host = Some("0".into());
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    for id in ["queued", "cap", "resume", "admitted"] {
        let mut item = model.clone();
        item.id = id.into();
        if id == "cap" || id == "resume" {
            item.phase = wrq_runner::Phase::Paused;
            item.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
                wrq_runner::PauseKind::Cap,
                "at cap",
            )));
        }
        if id == "resume" {
            item.resume = Some(crate::Resume {
                size: None,
                memory_mib: Some(512),
                timeout_secs: Some(99),
            });
        }
        if id == "admitted" {
            item.admitted = Some(crate::Admitted {
                cpu_rounded_from: None,
                cpu_rounding: None,
                cpus: 1,
                pool_size: None,
                pool_lent: false,
                memory_mib: 768,
                cap_secs: Some(88),
                disk_cap_mib: None,
            });
        }
        coordinator.state.jobs.insert(id.into(), item);
    }
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    for id in ["queued", "cap", "resume", "admitted"] {
        let compact = before.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        let (memory, _, _, cap, pause, _) = crate::jobs::list_config_figures(&before, compact);
        assert_eq!(serde_json::json!(memory), old["mem_gib"]);
        assert_eq!(serde_json::json!(cap), old["cap_s"]);
        if id == "cap" || id == "resume" {
            assert_eq!(pause["tla"]["cap_s"], old["pause"]["tla"]["cap_s"]);
        }
    }
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2]\n[memory]\ntotal='16GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='3GiB'\ntime_cap='7m'\n").unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in ["queued", "cap", "resume", "admitted"] {
        assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
        let compact = after.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        assert_eq!(
            serde_json::json!(crate::jobs::list_config_figures(&after, compact).0),
            old["mem_gib"],
            "{id}"
        );
        let (_, _, _, cap, pause, _) = crate::jobs::list_config_figures(&after, compact);
        assert_eq!(serde_json::json!(cap), old["cap_s"], "{id}");
        if id == "cap" || id == "resume" {
            assert_eq!(pause["tla"]["cap_s"], old["pause"]["tla"]["cap_s"]);
        }
    }
}

#[test]
fn pool_host_figures_follow_reload_without_dirtying_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.id = "model".into();
    model.name = "model".into();
    model.host = Some("0".into());
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    coordinator.state.jobs.insert(model.id.clone(), model);
    coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("0".into());
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let record = before.jobs["model"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["model"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&before, record).1),
        old["cpus"]
    );
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n[container]\nmemory_cap='16MiB'\n").unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["model"],
        &after.jobs["model"]
    ));
    let record = after.jobs["model"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["model"],
        "fixture",
        false,
    )
    .unwrap();
    let (_, cpus, workers, _, _, _) = crate::jobs::list_config_figures(&after, record);
    assert_eq!(serde_json::json!(cpus), old["cpus"]);
    assert_eq!(serde_json::json!(workers), old["workers"]);
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["job-1"],
        &after.jobs["job-1"]
    ));
    let container = after.jobs["job-1"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&after, container).0),
        old["mem_gib"]
    );
    assert_eq!(
        serde_json::json!(crate::jobs::list_config_figures(&after, container).5),
        old["memory_note"]
    );
}
