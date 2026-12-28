// Admission tests; included in the original test module.

#[test]
fn host_config_refuses_the_old_tests_pool_table() {
    for setting in [
        "",
        "cpus = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]\n",
        "mode = 'limit'\n",
        "mode = 'quota'\n",
    ] {
        let error = HostConfig::parse(&format!("{PVE}\n[pools.tests]\n{setting}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("[pools.tests]"), "{error}");
        assert!(error.contains("[cpus] general"), "{error}");
        assert!(error.contains("always on"), "{error}");
    }
}

#[test]
fn job_host_template_parses() {
    HostConfig::parse(include_str!(
        "../../../../../../examples/job-host/host.toml"
    ))
    .unwrap();
}

#[test]
fn pve_example_tests_pool_uses_limit_mode() {
    let config = HostConfig::parse(pve_toml()).unwrap();
    let pool = config.tests_pool().unwrap();
    assert_eq!(pool.cpus, (16..32).collect::<Vec<_>>());
}

#[test]
fn a_legacy_snapshot_without_a_tests_pool_still_decodes() {
    let mut old = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("tests_pool");
    assert!(old.try_into::<HostConfig>().unwrap().tests_pool().is_none());
}

#[test]
fn admission_switches_can_be_enabled_without_pool_settings() {
    let default = HostConfig::parse(PVE).unwrap();
    let value = toml::Value::try_from(&default).unwrap();
    assert_eq!(value["admit_by_history"]["cpu"].as_bool(), Some(false));
    assert_eq!(value["admit_by_history"]["memory"].as_bool(), Some(false));
    assert_eq!(value["lend_tla_as_pool"].as_bool(), Some(false));
    assert_eq!(value["freeze_on_overload"].as_bool(), Some(false));

    for (name, input) in [
        ("admit_by_history.cpu", "[admit_by_history]\ncpu = true\n"),
        (
            "admit_by_history.memory",
            "[admit_by_history]\nmemory = true\n",
        ),
        ("admit_by_load.enabled", "[admit_by_load]\nenabled = true\n"),
        ("lend_tla_as_pool", "lend_tla_as_pool = true\n"),
        ("freeze_on_overload", "freeze_on_overload = true\n"),
    ] {
        let config = HostConfig::parse(&format!("{input}{PVE}")).unwrap();
        let value = toml::Value::try_from(config).unwrap();
        let enabled = match name {
            "admit_by_history.cpu" => &value["admit_by_history"]["cpu"],
            "admit_by_history.memory" => &value["admit_by_history"]["memory"],
            "admit_by_load.enabled" => &value["admit_by_load"]["enabled"],
            _ => &value[name],
        };
        assert_eq!(enabled.as_bool(), Some(true));
    }

    let mut old = toml::Value::try_from(default).unwrap();
    for key in [
        "admit_by_history",
        "admit_by_load",
        "lend_tla_as_pool",
        "freeze_on_overload",
    ] {
        old.as_table_mut().unwrap().remove(key);
    }
    let restored: HostConfig = old.try_into().unwrap();
    assert_eq!(restored, HostConfig::parse(PVE).unwrap());
}

#[test]
fn lent_pool_requires_general_cpus_for_reclaim() {
    let model_only = "[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    assert!(HostConfig::parse(model_only)
        .unwrap()
        .tests_pool()
        .unwrap()
        .cpus
        .is_empty());
    let error = refused(&format!("lend_tla_as_pool = true\n{model_only}")).to_string();
    assert!(
        error.contains("lend_tla_as_pool") && error.contains("[cpus] general"),
        "{error}"
    );
}

#[test]
fn ci_lending_defaults_off_and_requires_lent_pool() {
    let default = HostConfig::parse(PVE).unwrap();
    assert!(!default.lend_ci_as_pool);
    let mut old = toml::Value::try_from(default).unwrap();
    old.as_table_mut().unwrap().remove("lend_ci_as_pool");
    assert!(!old.try_into::<HostConfig>().unwrap().lend_ci_as_pool);

    let enabled = "lend_ci_as_pool = true\n";
    let error = HostConfig::parse(&format!("{enabled}{PVE}")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "lend_ci_as_pool requires lend_tla_as_pool"
    );
    let config = HostConfig::parse(&format!("{enabled}lend_tla_as_pool = true\n{PVE}")).unwrap();
    assert!(config.lend_ci_as_pool);
}

#[test]
fn load_overbooking_validates_settings_and_ignores_the_old_cap() {
    let default = HostConfig::parse(PVE).unwrap().admit_by_load;
    assert_eq!(
        (
            default.admit_below_load_pct,
            default.target_load_pct,
            default.settle_secs
        ),
        (70, 85, 30)
    );
    for settings in [
        "admit_below_load_pct=0",
        "admit_below_load_pct=86",
        "target_load_pct=101",
        "contention_max_share=1.1",
        "contention_max_share=nan",
    ] {
        assert!(HostConfig::parse(&format!("[admit_by_load]\n{settings}\n{PVE}")).is_err());
    }
    let legacy = "[admit_by_load]\nenabled=false\nhold_pressure_pct=90\nresume_pressure_pct=75\nsettle_secs=30";
    let with_cap = HostConfig::parse(&format!("{legacy}\noverbook_cap=1.5\n{PVE}")).unwrap();
    assert_eq!(with_cap.admit_by_load, default);
    assert!(HostConfig::parse(&format!("{legacy}\nunknown_key=1\n{PVE}")).is_err());
    let mut stored = toml::Table::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    stored.insert(
        "admit_by_load".into(),
        toml::Value::Table("enabled=false\noverbook_cap=1.5".parse().unwrap()),
    );
    let restored: HostConfig = stored.try_into().unwrap();
    assert_eq!(restored.admit_by_load, default);
}

#[test]
fn start_confirmation_defaults_to_120_seconds_and_zero_disables_it() {
    let implicit = HostConfig::parse(PVE).unwrap();
    let enabled = HostConfig::parse(&format!("[admit_by_load]\nenabled=true\n{PVE}")).unwrap();
    let disabled =
        HostConfig::parse(&format!("[admit_by_load]\nstart_confirm_secs=0\n{PVE}")).unwrap();
    assert_eq!(implicit.admit_by_load.start_confirm_secs, 120);
    assert_eq!(enabled.admit_by_load.start_confirm_secs, 120);
    assert_eq!(disabled.admit_by_load.start_confirm_secs, 0);
    for config in [implicit, disabled.clone()] {
        let expected = config.admit_by_load.start_confirm_secs;
        let saved = serde_json::to_value(crate::Ledger::new(config)).unwrap();
        let reopened: crate::Ledger = serde_json::from_value(saved).unwrap();
        assert_eq!(reopened.config().admit_by_load.start_confirm_secs, expected);
    }
    let mut legacy = serde_json::to_value(crate::Ledger::new(disabled)).unwrap();
    legacy["config"]
        .as_object_mut()
        .unwrap()
        .remove("admit_by_load");
    let reopened: crate::Ledger = serde_json::from_value(legacy).unwrap();
    assert_eq!(reopened.config().admit_by_load.start_confirm_secs, 0);
}

#[test]
fn warmup_secs_defaults_to_60_seconds_and_round_trips_in_ledger() {
    let implicit = HostConfig::parse(PVE).unwrap();
    let custom = HostConfig::parse(&format!("[admit_by_load]\nwarmup_secs=90\n{PVE}")).unwrap();
    let disabled = HostConfig::parse(&format!("[admit_by_load]\nwarmup_secs=0\n{PVE}")).unwrap();
    assert_eq!(implicit.admit_by_load.warmup_secs, 60);
    assert_eq!(custom.admit_by_load.warmup_secs, 90);
    assert_eq!(disabled.admit_by_load.warmup_secs, 0);
    for config in [implicit, custom, disabled] {
        let expected = config.admit_by_load.warmup_secs;
        let saved = serde_json::to_value(crate::Ledger::new(config)).unwrap();
        assert!(saved["config"]["admit_by_load"]
            .as_object()
            .unwrap()
            .get("warmup_secs")
            .is_none());
        let reopened: crate::Ledger = serde_json::from_value(saved).unwrap();
        assert_eq!(reopened.config().admit_by_load.warmup_secs, expected);
    }
    let mut legacy =
        serde_json::to_value(crate::Ledger::new(HostConfig::parse(PVE).unwrap())).unwrap();
    legacy["config"]
        .as_object_mut()
        .unwrap()
        .remove("saved_warmup_secs");
    let reopened: crate::Ledger = serde_json::from_value(legacy).unwrap();
    assert_eq!(reopened.config().admit_by_load.warmup_secs, 60);
}

#[test]
fn load_brake_thresholds_are_ordered_percentages() {
    let default = HostConfig::parse(PVE).unwrap().admit_by_load;
    assert!(!default.enabled);
    for (hold, resume) in [(101, 5), (10, 101), (5, 5), (4, 5), (10, -1), (-1, 0)] {
        let error = HostConfig::parse(&format!(
            "[admit_by_load]\nhold_pressure_pct={hold}\nresume_pressure_pct={resume}\n{PVE}"
        ))
        .unwrap_err();
        assert!(error.to_string().contains("pressure_pct"), "{error}");
    }
    HostConfig::parse(&format!(
        "[admit_by_load]\nhold_pressure_pct=100\nresume_pressure_pct=0\n{PVE}"
    ))
    .unwrap();
}

#[test]
fn admission_cpu_percentile_accepts_only_stored_figures() {
    let default = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    assert_eq!(
        default["admit_by_history"]["cpu_percentile"].as_str(),
        Some("p90")
    );
    for percentile in ["median", "p90", "peak"] {
        let config = HostConfig::parse(&format!(
            "[admit_by_history]\ncpu_percentile = \"{percentile}\"\n{PVE}"
        ))
        .unwrap();
        let value = toml::Value::try_from(config).unwrap();
        assert_eq!(
            value["admit_by_history"]["cpu_percentile"].as_str(),
            Some(percentile)
        );
    }
    let error = HostConfig::parse(&format!(
        "[admit_by_history]\ncpu_percentile = \"p95\"\n{PVE}"
    ))
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("median") && error.contains("p90") && error.contains("peak"),
        "{error}"
    );
}

#[test]
fn admission_history_limits_have_defaults_and_refuse_invalid_values() {
    let default = HostConfig::parse(PVE).unwrap().admit_by_history;
    assert_eq!(
        (
            default.cpu_history_attempts,
            default.cpu_min_attempts,
            default.cpu_live_window_secs
        ),
        (10, 3, 30)
    );
    let config = HostConfig::parse(&format!("[admit_by_history]\ncpu_history_attempts=5\ncpu_min_attempts=2\ncpu_live_window_secs=12\n{PVE}")).unwrap();
    assert_eq!(
        (
            config.admit_by_history.cpu_history_attempts,
            config.admit_by_history.cpu_min_attempts,
            config.admit_by_history.cpu_live_window_secs
        ),
        (5, 2, 12)
    );
    for field in [
        "cpu_history_attempts",
        "cpu_min_attempts",
        "cpu_live_window_secs",
    ] {
        let err = HostConfig::parse(&format!("[admit_by_history]\n{field}=0\n{PVE}"))
            .unwrap_err()
            .to_string();
        assert!(err.contains(field), "{err}");
    }
    let err = HostConfig::parse(&format!(
        "[admit_by_history]\ncpu_history_attempts=2\ncpu_min_attempts=3\n{PVE}"
    ))
    .unwrap_err()
    .to_string();
    assert!(err.contains("cpu_min_attempts"), "{err}");
}

#[test]
fn contention_thresholds_are_percentages() {
    let as_table = |history| toml::Value::try_from(history).unwrap();
    let defaults = as_table(HostConfig::parse(PVE).unwrap().admit_by_history);
    assert_eq!(defaults["contention_pool_load_pct"].as_integer(), Some(90));
    assert_eq!(defaults["contention_container_pct"].as_integer(), Some(10));
    let legacy = HostConfig::parse(&format!(
        "[admit_by_history]\ncontention_host_pct=101\n{PVE}"
    ))
    .unwrap()
    .admit_by_history;
    assert_eq!(legacy.contention_host_pct, Some(101));
    assert_eq!(legacy.contention_pool_load_pct, 90);
    for field in ["contention_pool_load_pct", "contention_container_pct"] {
        for pct in [0, 100] {
            let config =
                HostConfig::parse(&format!("[admit_by_history]\n{field}={pct}\n{PVE}")).unwrap();
            assert_eq!(
                as_table(config.admit_by_history)[field].as_integer(),
                Some(pct)
            );
        }
        for pct in [-1, 101] {
            let error = HostConfig::parse(&format!("[admit_by_history]\n{field}={pct}\n{PVE}"))
                .unwrap_err();
            assert!(error.to_string().contains(field));
        }
    }
}

#[test]
fn storage_shared_volumes_parses_and_validates() {
    assert!(HostConfig::parse(PVE)
        .unwrap()
        .storage
        .shared_volumes
        .is_empty());
    let config = HostConfig::parse(&format!(
        "[storage]\nshared_volumes = [\"cargo-registry\", \"sccache\"]\n{PVE}"
    ))
    .unwrap();
    assert_eq!(
        config.storage.shared_volumes,
        vec!["cargo-registry".to_owned(), "sccache".to_owned()]
    );
    for bad in ["", "bad/name", "bad name"] {
        let error = HostConfig::parse(&format!("[storage]\nshared_volumes = [\"{bad}\"]\n{PVE}"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("shared_volumes"), "{error}");
    }
}

#[test]
fn update_source_validates_required_fields_for_forgejo_and_allows_github_release() {
    let gh = HostConfig::parse(&format!(
        "{PVE}\n[update]\nsource = 'github-release'\nrepository = 'https://github.com/martynovs/wrq'\n"
    ))
    .unwrap();
    let update = gh.update.unwrap();
    assert_eq!(update.source, crate::UpdateSource::GithubRelease);
    assert_eq!(update.branch, "");
    assert!(update.token_file.as_os_str().is_empty());

    let missing_branch = refused(&format!(
        "{PVE}\n[update]\nrepository = 'https://forge.invalid/wrq'\ntoken_file = '/run/secrets/tok'\n"
    ));
    assert!(
        matches!(missing_branch, ConfigError::InvalidUpdate(msg) if msg.contains("branch")),
        "{missing_branch}"
    );
    let missing_token = refused(&format!(
        "{PVE}\n[update]\nrepository = 'https://forge.invalid/wrq'\nbranch = 'main'\n"
    ));
    assert!(
        matches!(missing_token, ConfigError::InvalidUpdate(msg) if msg.contains("token_file")),
        "{missing_token}"
    );
}
