#[test]
fn displayed_host_follows_pool_presence_without_dirtying_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    for (id, host) in [
        ("present", Some("0")),
        ("absent", None),
        ("replaced", Some("1")),
    ] {
        let mut job = base.clone();
        job.id = id.into();
        job.host = host.map(str::to_owned);
        coordinator.state.jobs.insert(id.into(), job);
    }
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    for (hosts, local_host) in [
        (Some(vec!["linux/amd64"]), "fixture"),
        (Some(vec!["linux/arm64", "linux/amd64"]), "fixture"),
        (None, "replacement"),
    ] {
        coordinator.state.pool = hosts.map(|hosts| crate::pool_config_tests::pool(&hosts));
        let after = cache.publish(&mut coordinator.state, local_host);
        for id in ["present", "absent", "replaced"] {
            assert!(std::sync::Arc::ptr_eq(&before.jobs[id], &after.jobs[id]));
            let compact = after.jobs[id].as_ref().as_ref().unwrap();
            let old = crate::http_views::job(
                &coordinator.state,
                &coordinator.state.jobs[id],
                local_host,
                false,
            )
            .unwrap();
            assert_eq!(
                serde_json::json!(crate::jobs::list_dynamic(&after, compact, 0).2),
                old["host"],
                "{id}"
            );
        }
    }
}

#[test]
fn displayed_host_recovers_attempt_host_when_pool_is_removed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
    ));
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    coordinator.state.pool = None;
    let after = cache.publish(&mut coordinator.state, "fixture");
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["job-1"],
        &after.jobs["job-1"]
    ));
    let compact = after.jobs["job-1"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "fixture",
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::json!(crate::jobs::list_dynamic(&after, compact, 0).2),
        old["host"]
    );
    assert_eq!(old["host"], "test");
}

fn override_cpus_follow_reload(kind: &str) {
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
    match kind {
        "attempt" => {
            model.attempt = Some(crate::AttemptStatus::from(
                &crate::level_facts_tests::attempt_after("model", 0, &[]),
            ))
        }
        "resume" => model.resume = Some(crate::Resume::default()),
        "checkpoint" => {
            model.checkpoint = Some(wrq_runner::Checkpoint {
                attempt: "a".into(),
                recovery: wrq_runner::Recovery {
                    cpus: 1,
                    fingerprint: Some(55),
                },
            })
        }
        _ => unreachable!(),
    }
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    assert!(std::sync::Arc::ptr_eq(
        &before.jobs["model"],
        &after.jobs["model"]
    ));
    let compact = after.jobs["model"].as_ref().as_ref().unwrap();
    let old = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["model"],
        "fixture",
        false,
    )
    .unwrap();
    let (_, cpus, workers, _, _, _) = crate::jobs::list_config_figures(&after, compact);
    assert_eq!(serde_json::json!(cpus), old["cpus"]);
    assert_eq!(serde_json::json!(workers), old["workers"]);
}

#[test]
fn tlc_checkpoint_and_admitted_cpus_keep_recorded_values() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.name = "model".into();
    model.job_file =
        "[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    model.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "a".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: Some(55),
        },
    });
    for id in ["checkpoint", "admitted"] {
        let mut item = model.clone();
        item.id = id.into();
        if id == "admitted" {
            item.admitted = Some(crate::Admitted {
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
        coordinator.state.jobs.insert(id.into(), item);
    }
    let mut cache = crate::jobs::ListViewCache::default();
    let before = cache.publish(&mut coordinator.state, "fixture");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    coordinator.state.ledger.reload(config);
    let after = cache.publish(&mut coordinator.state, "fixture");
    for id in ["checkpoint", "admitted"] {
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
        assert_eq!(workers, Some(1));
    }
}

#[test]
fn attempt_cpus_follow_reload() {
    override_cpus_follow_reload("attempt");
}
#[test]
fn resume_cpus_follow_reload() {
    override_cpus_follow_reload("resume");
}
#[test]
fn checkpoint_cpus_follow_reload() {
    override_cpus_follow_reload("checkpoint");
}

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

#[test]
fn dynamic_list_values_match_old_order_and_attempt_times() {
    use wrq_core::{JobId, JobKind, JobRequest};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    let mut running = coordinator.state.jobs["job-1"].clone();
    running.phase = wrq_runner::Phase::Running;
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
    let now = crate::service::now();
    attempt.started_ms = now - 5000;
    attempt.ended_ms = None;
    running.attempt = Some(attempt.clone());
    coordinator.state.jobs.insert(running.id.clone(), running);
    let mut frozen = coordinator.state.jobs["job-1"].clone();
    frozen.id = "frozen".into();
    frozen.frozen = true;
    coordinator.state.jobs.insert(frozen.id.clone(), frozen);
    for (id, priority, held) in [
        ("low", 1, false),
        ("high", 99, false),
        ("same", 99, false),
        ("held", 50, true),
    ] {
        let mut job = coordinator.state.jobs["job-1"].clone();
        job.id = id.into();
        job.phase = wrq_runner::Phase::Queued;
        job.attempt = None;
        coordinator.state.jobs.insert(id.into(), job);
        coordinator
            .state
            .ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: Some(priority),
                cpus: Some(1),
                memory_mib: Some(64),
                size: None,
            })
            .unwrap();
        if held {
            assert!(coordinator.state.ledger.hold(&JobId::new(id)));
        }
    }
    let mut ended = coordinator.state.jobs["job-1"].clone();
    ended.id = "ended".into();
    ended.phase = wrq_runner::Phase::Ended;
    attempt.ended_ms = Some(now - 1000);
    ended.attempt = Some(attempt);
    let mut paused = ended.clone();
    paused.id = "paused".into();
    paused.phase = wrq_runner::Phase::Paused;
    coordinator.state.jobs.insert(paused.id.clone(), paused);
    coordinator.state.jobs.insert(ended.id.clone(), ended);
    coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
        since_ms: now,
        reason: "test".into(),
    });
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    for (id, position) in [
        ("job-1", None),
        ("frozen", None),
        ("high", Some(1)),
        ("same", Some(2)),
        ("held", Some(3)),
        ("low", Some(4)),
        ("ended", None),
        ("paused", None),
    ] {
        let compact = snapshot.jobs[id].as_ref().as_ref().unwrap();
        let old = crate::http_views::job(
            &coordinator.state,
            &coordinator.state.jobs[id],
            "fixture",
            false,
        )
        .unwrap();
        let (elapsed, actual_position, _) = crate::jobs::list_dynamic(&snapshot, compact, now);
        assert_eq!(actual_position, position, "{id}");
        assert_eq!(serde_json::json!(actual_position), old["position"], "{id}");
        let old_elapsed = old["elapsed_s"].as_u64().unwrap();
        assert!(old_elapsed >= elapsed && old_elapsed <= elapsed + 1, "{id}");
        let (later, later_position, _) =
            crate::jobs::list_dynamic(&snapshot, compact, now + 10_000);
        assert_eq!(later_position, position);
        assert_eq!(
            later,
            elapsed
                + if id == "job-1" || id == "frozen" {
                    10
                } else {
                    0
                },
            "{id}"
        );
    }
    let compact = snapshot.jobs["job-1"].as_ref().as_ref().unwrap();
    assert_eq!(
        crate::jobs::list_dynamic(&snapshot, compact, now - 10_000).0,
        0
    );
}

#[test]
fn dynamic_list_positions_follow_pool_order() {
    use wrq_core::{JobId, JobKind, JobRequest};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut high = coordinator.state.jobs["job-1"].clone();
    high.id = "high".into();
    coordinator.state.jobs.insert(high.id.clone(), high);
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: JobRequest {
            id: JobId::new("low"),
            kind: JobKind::Container,
            priority: Some(1),
            cpus: Some(1),
            memory_mib: Some(64),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: JobRequest {
            id: JobId::new("high"),
            kind: JobKind::Container,
            priority: Some(99),
            cpus: Some(1),
            memory_mib: Some(64),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    coordinator.state.pool = Some(pool);
    let mut cache = crate::jobs::ListViewCache::default();
    let pool_snapshot = cache.publish(&mut coordinator.state, "fixture");
    let compact = pool_snapshot.jobs["high"].as_ref().as_ref().unwrap();
    assert_eq!(
        crate::jobs::list_dynamic(&pool_snapshot, compact, 0).1,
        Some(1)
    );
}

#[test]
fn compact_views_preserve_model_specific_fields() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut model = coordinator.state.jobs["job-1"].clone();
    model.id = "model-1".into();
    model.name = "model".into();
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let mut actual =
        serde_json::to_value(snapshot.jobs["model-1"].as_ref().as_ref().unwrap()).unwrap();
    let mut expected = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["model-1"],
        "fixture",
        false,
    )
    .unwrap();
    actual.as_object_mut().unwrap().remove("queued_s_ago");
    expected.as_object_mut().unwrap().remove("queued_s_ago");
    expected.as_object_mut().unwrap().remove("elapsed_s");
    expected.as_object_mut().unwrap().remove("position");
    assert_eq!(actual, expected);
}

#[test]
fn compact_views_refresh_only_changed_jobs() {
    use std::sync::Arc;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut second = coordinator.state.jobs["job-1"].clone();
    second.id = "job-2".into();
    coordinator.state.jobs.insert(second.id.clone(), second);
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    assert!(snapshot.pool.is_none());
    assert_eq!(
        snapshot.ledger.config().allow_privileged,
        coordinator.state.ledger.config().allow_privileged
    );
    let first = snapshot.jobs;
    let before = Arc::clone(&first["job-1"]);
    let other = Arc::clone(&first["job-2"]);
    let unchanged = cache.publish(&mut coordinator.state, "fixture").jobs;
    assert!(Arc::ptr_eq(&before, &unchanged["job-1"]));
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let changed = cache.publish(&mut coordinator.state, "fixture").jobs;
    assert!(!Arc::ptr_eq(&before, &changed["job-1"]));
    assert!(Arc::ptr_eq(&other, &changed["job-2"]));
    assert_ne!(
        serde_json::to_value(before.as_ref().as_ref().unwrap()).unwrap()["state"],
        serde_json::to_value(changed["job-1"].as_ref().as_ref().unwrap()).unwrap()["state"]
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().job_file = "not valid toml [".into();
    assert!(cache.publish(&mut coordinator.state, "fixture").jobs["job-1"].is_err());
    coordinator.state.jobs.remove("job-1");
    assert!(!cache
        .publish(&mut coordinator.state, "fixture")
        .jobs
        .contains_key("job-1"));
}

#[cfg(target_os = "linux")]
#[test]
fn compact_views_bound_owned_bytes_per_ended_job() {
    const ENDED: usize = 64;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut empty_cache = crate::jobs::ListViewCache::default();
    let before = crate::allocation_tests::start();
    let baseline = empty_cache.publish(&mut coordinator.state, "fixture");
    let fixed = before.finish();
    assert_eq!(baseline.jobs.len(), 1);

    crate::runner_use_tests::ended_jobs(&mut coordinator, ENDED, (60, 120));
    let mut cache = crate::jobs::ListViewCache::default();
    let before = crate::allocation_tests::start();
    let first = cache.publish(&mut coordinator.state, "fixture").jobs;
    let used = before.finish() - fixed;
    assert_eq!(first.len(), ENDED + 1);
    // Scale the original 5 MiB / 3,000 ended job bound, excluding the fixed cost.
    let bound = 5 * 1024 * 1024 * isize::try_from(ENDED).unwrap() / 3000;
    assert!((0..=bound).contains(&used), "cache added {used} bytes");
}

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
