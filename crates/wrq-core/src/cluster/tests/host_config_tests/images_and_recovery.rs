// Images and recovery tests; included in the original test module.

#[test]
fn deploy_max_load_accepts_valid_operator_thresholds_without_changing_service_config() {
    let default = HostConfig::parse(PVE).unwrap();
    for value in ["21", "21.5"] {
        let config = HostConfig::parse(&format!("deploy_max_load = {value}\n{PVE}")).unwrap();
        assert_eq!(config, default);
    }
    for value in ["-1", "nan", "inf"] {
        let error = HostConfig::parse(&format!("deploy_max_load = {value}\n{PVE}")).unwrap_err();
        assert!(error.to_string().contains("deploy_max_load"));
    }
}

#[test]
fn recovery_parallelism_defaults_to_eight_and_must_be_positive() {
    assert_eq!(
        HostConfig::parse(PVE).unwrap().recovery_parallelism.get(),
        8
    );
    let config = HostConfig::parse(&format!("recovery_parallelism = 1\n{PVE}")).unwrap();
    assert_eq!(config.recovery_parallelism.get(), 1);
    let error = HostConfig::parse(&format!("recovery_parallelism = 0\n{PVE}")).unwrap_err();
    assert!(error.to_string().contains("recovery_parallelism"));
}

#[test]
fn state_retention_defaults_and_configuration() {
    let defaults = HostConfig::parse(PVE).unwrap().retention;
    assert_eq!((defaults.attempts, defaults.archives), (259_200, 259_200));
    for (block, expected) in [
        ("attempts='4h'", (14_400, 259_200)),
        ("archives='8h'", (259_200, 28_800)),
        ("attempts='0s'\narchives='1m'", (0, 60)),
    ] {
        let retention = HostConfig::parse(&format!("{PVE}\n[retention]\n{block}"))
            .unwrap()
            .retention;
        assert_eq!((retention.attempts, retention.archives), expected);
    }
    assert!(HostConfig::parse(&format!("{PVE}\n[retention]\narchive='1h'")).is_err());
    assert!(
        HostConfig::parse(&format!("{PVE}\n[retention]\nattempts='x'"))
            .unwrap_err()
            .to_string()
            .contains("retention.attempts")
    );
}

#[test]
fn metric_retention_defaults_and_configuration() {
    let default = HostConfig::parse(PVE).unwrap();
    assert_eq!(
        (default.metrics.raw_days, default.metrics.rollup_days),
        (14, 365)
    );
    let configured = HostConfig::parse(&format!(
        "{PVE}\n[metrics]\nraw_days = 3\nrollup_days = 90\n"
    ))
    .unwrap();
    assert_eq!(
        (configured.metrics.raw_days, configured.metrics.rollup_days),
        (3, 90)
    );
    assert!(HostConfig::parse(&format!("{PVE}\n[metrics]\nunknown = 1\n")).is_err());
}

#[test]
fn declared_base_image_retention_has_its_own_limit() {
    assert_eq!(HostConfig::parse(PVE).unwrap().image_keep_base_versions, 3);
    let config = HostConfig::parse(&format!("{PVE}\n[images]\nkeep_base_versions = 5\n")).unwrap();
    assert_eq!(config.image_keep_base_versions, 5);
    assert_eq!(config.image_keep_versions, 2);
    assert_eq!(config.image_sweep_interval_secs, 600);
    assert_eq!(config.image_prepared_min_age_secs, 10_800);
    assert_eq!(config.image_count_warn, 300);
    assert_eq!(config.image_inspect_batch.get(), 100);
    assert_eq!(config.image_job_min_age_secs, 3600);
    let error =
        HostConfig::parse(&format!("{PVE}\n[images]\nkeep_base_versions = 0\n")).unwrap_err();
    assert!(error.to_string().contains("images.keep_base_versions"));
}

#[test]
fn keep_versions_below_one_is_refused() {
    assert_eq!(HostConfig::parse(PVE).unwrap().image_keep_versions, 2);
    assert_eq!(
        HostConfig::parse(&format!("{PVE}\n[images]\nkeep_versions = 3\n"))
            .unwrap()
            .image_keep_versions,
        3
    );
    let mut old = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("image_keep_versions");
    assert_eq!(old.try_into::<HostConfig>().unwrap().image_keep_versions, 2);
    let error = HostConfig::parse(&format!("{PVE}\n[images]\nkeep_versions = 0\n"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("images.keep_versions") && error.contains("above zero"),
        "{error}"
    );
}

#[test]
fn image_sweep_intervals_are_positive_durations() {
    let input = |settings: &str| format!("{settings}\n{PVE}");
    let config = HostConfig::parse(&input(
        "image_sweep_interval='11m'\nimage_job_min_age='2h'\nimage_prepared_min_age='3h'\nimage_teardown_grace='3m'\nimage_count_warn=123\nimage_inspect_batch=25",
    ))
    .unwrap();
    assert_eq!(config.image_count_warn, 123);
    assert_eq!(config.image_inspect_batch.get(), 25);
    let error = HostConfig::parse(&input("image_inspect_batch=0")).unwrap_err();
    assert!(error.to_string().contains("image_inspect_batch"));
    assert_eq!(config.image_sweep_interval_secs, 660);
    assert_eq!(config.image_job_min_age_secs, 7200);
    assert_eq!(config.image_prepared_min_age_secs, 10_800);
    assert_eq!(config.image_teardown_grace_secs, 180);
    for field in [
        "image_sweep_interval",
        "image_job_min_age",
        "image_prepared_min_age",
        "image_teardown_grace",
    ] {
        for value in ["0s", "unknown"] {
            let error = HostConfig::parse(&input(&format!("{field}='{value}'"))).unwrap_err();
            assert!(error.to_string().contains(field));
        }
    }
}

#[test]
fn tools_size_is_configured_and_checked() {
    let default = HostConfig::parse(PVE).unwrap();
    let mut old = toml::Value::try_from(default.clone()).unwrap();
    old.as_table_mut().unwrap().remove("tools");
    assert_eq!(
        old.try_into::<HostConfig>().unwrap().tools.max_size_bytes,
        crate::tools_volume::DEFAULT_MAX_BYTES
    );
    assert_eq!(
        toml::Value::try_from(default).unwrap()["tools"]["max_size_bytes"].as_integer(),
        Some(40_i64 * 1024 * 1024 * 1024)
    );
    let config = HostConfig::parse(&format!("{PVE}\n[tools]\nmax_size = '10GiB'\n")).unwrap();
    assert_eq!(
        toml::Value::try_from(config).unwrap()["tools"]["max_size_bytes"].as_integer(),
        Some(10_i64 * 1024 * 1024 * 1024)
    );
    for size in ["0", "lots"] {
        let error = HostConfig::parse(&format!("{PVE}\n[tools]\nmax_size = '{size}'\n"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("tools.max_size"), "{error}");
    }
}

#[test]
fn privileged_jobs_are_off_by_default_and_in_the_pve_example() {
    assert!(!HostConfig::parse(PVE).unwrap().allow_privileged);
    assert!(!HostConfig::parse(pve_toml()).unwrap().allow_privileged);
    let config = HostConfig::parse(&format!("allow_privileged = true\n{PVE}")).unwrap();
    assert!(config.allow_privileged);
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut().unwrap().remove("allow_privileged");
    assert!(!old.try_into::<HostConfig>().unwrap().allow_privileged);
}

fn refused(text: &str) -> ConfigError {
    HostConfig::parse(text).unwrap_err()
}
