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
                serde_json::json!(
                    crate::jobs::list_dynamic(&after, compact, wrq_core::UnixMillis::default()).2
                ),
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
        serde_json::json!(
            crate::jobs::list_dynamic(&after, compact, wrq_core::UnixMillis::default()).2
        ),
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
