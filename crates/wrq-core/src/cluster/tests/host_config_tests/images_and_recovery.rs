// Images and recovery tests; included in the original test module.

#[test]
fn deploy_max_load_accepts_valid_operator_thresholds_without_changing_service_config() {
    let default = HostConfig::parse(CFG).unwrap();
    for value in ["21", "21.5"] {
        let config = HostConfig::parse(&format!("deploy_max_load = {value}\n{CFG}")).unwrap();
        assert_eq!(config, default);
    }
    for value in ["-1", "nan", "inf"] {
        let error = HostConfig::parse(&format!("deploy_max_load = {value}\n{CFG}")).unwrap_err();
        assert!(error.to_string().contains("deploy_max_load"));
    }
}

#[test]
fn recovery_parallelism_defaults_to_eight_and_must_be_positive() {
    assert_eq!(
        HostConfig::parse(CFG).unwrap().recovery_parallelism.get(),
        8
    );
    let config = HostConfig::parse(&format!("recovery_parallelism = 1\n{CFG}")).unwrap();
    assert_eq!(config.recovery_parallelism.get(), 1);
    let error = HostConfig::parse(&format!("recovery_parallelism = 0\n{CFG}")).unwrap_err();
    assert!(error.to_string().contains("recovery_parallelism"));
}

#[test]
fn state_retention_defaults_and_configuration() {
    let defaults = HostConfig::parse(CFG).unwrap().retention;
    assert_eq!(
        (defaults.attempts.as_secs(), defaults.archives.as_secs()),
        (259_200, 259_200)
    );
    for (block, expected) in [
        ("attempts='4h'", (14_400, 259_200)),
        ("archives='8h'", (259_200, 28_800)),
        ("attempts='0s'\narchives='1m'", (0, 60)),
    ] {
        let retention = HostConfig::parse(&format!("{CFG}\n[retention]\n{block}"))
            .unwrap()
            .retention;
        assert_eq!(
            (retention.attempts.as_secs(), retention.archives.as_secs()),
            expected
        );
    }
    assert!(HostConfig::parse(&format!("{CFG}\n[retention]\narchive='1h'")).is_err());
    assert!(
        HostConfig::parse(&format!("{CFG}\n[retention]\nattempts='x'"))
            .unwrap_err()
            .to_string()
            .contains("attempts")
    );
    assert_eq!(
        serde_json::to_value(defaults).unwrap(),
        serde_json::json!({"attempts":"3d", "archives":"3d"})
    );
    assert!(serde_json::from_value::<crate::RetentionPolicy>(
        serde_json::json!({"attempts":259_200, "archives":259_200})
    )
    .is_err());
}

#[test]
fn metric_retention_defaults_and_configuration() {
    use std::time::Duration;

    let default = HostConfig::parse(CFG).unwrap();
    assert_eq!(default.metrics.raw_retention, Duration::from_hours(14 * 24));
    assert_eq!(
        default.metrics.rollup_retention,
        Duration::from_hours(365 * 24)
    );
    let configured = HostConfig::parse(&format!(
        "{CFG}\n[metrics]\nraw_retention = '3d'\nrollup_retention = '90d'\n"
    ))
    .unwrap();
    assert_eq!(
        configured.metrics.raw_retention,
        Duration::from_hours(3 * 24)
    );
    assert_eq!(
        configured.metrics.rollup_retention,
        Duration::from_hours(90 * 24)
    );
    assert_eq!(
        serde_json::to_value(&configured.metrics).unwrap(),
        serde_json::json!({"raw_retention":"3d", "rollup_retention":"90d"})
    );
    for invalid in [
        "raw_days = 3",
        "raw_retention = 3",
        "raw_retention = '3'",
        "unknown = 1",
    ] {
        assert!(
            HostConfig::parse(&format!("{CFG}\n[metrics]\n{invalid}\n")).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn ledger_config_keeps_policy_durations_at_their_original_resolution() {
    let config = HostConfig::parse(&format!(
        "image_sweep_interval = '11m'
image_job_min_age = '31m'
image_prepared_min_age = '2h'
image_teardown_grace = '9s'
{CFG}
[sizes.small]
time_cap = '13m'
[contact]
silent_after = '17s'
down_after = '5m'
lost_grace = '8m'
[metrics]
raw_retention = '4d'
rollup_retention = '31d'
[retention]
attempts = '17h'
archives = '3d'
[admission]
reserve_after = '2501ms'
reserve_max = '46m'
[admit_by_history]
cpu_profile_horizon = '18m'
cpu_live_window = '27s'
[admit_by_load]
settle = '11s'
ramp_max = '9m'
start_confirm = '7s'
reserve_after = '4m'
warmup = '31s'
[overload_freeze]
window = '15s'
"
    ))
    .unwrap();
    let saved = serde_json::to_value(crate::Ledger::new(config.clone())).unwrap();
    for (path, count) in [
        ("/image_sweep_interval_secs", 660),
        ("/image_job_min_age_secs", 1860),
        ("/image_prepared_min_age_secs", 7200),
        ("/image_teardown_grace_secs", 9),
        ("/sizes/small/time_cap_secs", 780),
        ("/sizes/medium/time_cap_secs", 1800),
        ("/sizes/big/time_cap_secs", 10800),
        ("/contact/silent_after_secs", 17),
        ("/contact/down_after_secs", 300),
        ("/contact/lost_grace_secs", 480),
        ("/metrics/raw_days", 4),
        ("/metrics/rollup_days", 31),
        ("/retention/attempts", 61_200),
        ("/retention/archives", 259_200),
        ("/admission/after_ms", 2501),
        ("/admission/max_ms", 2_760_000),
        ("/admit_by_history/cpu_profile_horizon_secs", 1080),
        ("/admit_by_history/cpu_live_window_secs", 27),
        ("/admit_by_load/settle_secs", 11),
        ("/saved_ramp_max_secs", 540),
        ("/saved_start_confirm_secs", 7),
        ("/saved_reserve_after_secs", 240),
        ("/saved_warmup_secs", 31),
        ("/overload_freeze/window_secs", 15),
    ] {
        assert_eq!(
            saved["config"]
                .pointer(path)
                .and_then(serde_json::Value::as_u64),
            Some(count),
            "{path}"
        );
    }
    let restored: crate::Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.config(), &config);
}

#[test]
fn enrollment_restores_numeric_durations_without_truncating_or_mixing_units() {
    use crate::stored_host_config;
    use serde_json::json;
    use std::time::Duration;

    let config = HostConfig::parse(&format!(
        "{CFG}\n[admission]\nreserve_after='2501ms'\nreserve_max='46m'"
    ))
    .unwrap();
    let mut saved = stored_host_config::serialize(&config, serde_json::value::Serializer).unwrap();
    assert_eq!(saved["admission"]["after_ms"], 2501);
    saved["metrics"]["raw_days"] = json!(u32::MAX);
    saved["admit_by_load"]["warmup_secs"] = json!(u32::MAX);
    saved["retention"]["attempts"] = json!(u64::MAX);
    let restored = stored_host_config::deserialize(saved).unwrap();
    assert_eq!(restored.admission, config.admission);
    assert_eq!(
        restored.metrics.raw_retention,
        Duration::from_hours(u64::from(u32::MAX) * 24)
    );
    assert_eq!(restored.admit_by_load.warmup_secs, u32::MAX);
    assert_eq!(restored.retention.attempts, Duration::from_secs(u64::MAX));
}

#[test]
fn enrollment_rejects_mixed_duration_keys_and_unrepresentable_counts() {
    use crate::stored_host_config;
    use serde_json::json;

    for (fields, field) in [
        (
            json!({"silent_after_secs": 30, "silent_after": "1m"}),
            "silent_after_secs",
        ),
        (json!({"lost_grace_secs": 1.5}), "lost_grace_secs"),
        (json!({"down_after_secs": "30s"}), "down_after_secs"),
    ] {
        let error = stored_host_config::deserialize(json!({"contact": fields})).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
    let too_large = u64::from(u32::MAX) + 1;
    let error = stored_host_config::deserialize(json!({"metrics": {"raw_days": too_large}}))
        .unwrap_err();
    assert!(error.to_string().contains("raw_days"), "{error}");

    let mut config = HostConfig::parse(CFG).unwrap();
    config.retention.attempts = std::time::Duration::from_millis(1500);
    let error = stored_host_config::serialize(&config, serde_json::value::Serializer).unwrap_err();
    assert!(error.to_string().contains("attempts"), "{error}");
}

#[test]
fn operator_policy_durations_reject_values_the_ledger_cannot_represent() {
    for (section, field, duration) in [
        ("metrics", "raw_retention", "36h"),
        ("metrics", "rollup_retention", "4294967296d"),
        ("retention", "attempts", "1500ms"),
        ("admission", "reserve_after", "1500us"),
        ("admit_by_history", "cpu_live_window", "1500ms"),
        ("admit_by_load", "ramp_max", "4294967296s"),
        ("admit_by_load", "warmup", "1500ms"),
        ("admit_by_load", "warmup", "4294967296s"),
        ("overload_freeze", "window", "4294967296s"),
    ] {
        let error =
            HostConfig::parse(&format!("{CFG}\n[{section}]\n{field}='{duration}'")).unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn declared_base_image_retention_has_its_own_limit() {
    assert_eq!(HostConfig::parse(CFG).unwrap().image_keep_base_versions, 3);
    let config = HostConfig::parse(&format!("{CFG}\n[images]\nkeep_base_versions = 5\n")).unwrap();
    assert_eq!(config.image_keep_base_versions, 5);
    assert_eq!(config.image_keep_versions, 2);
    assert_eq!(config.image_sweep_interval_secs, 600);
    assert_eq!(config.image_prepared_min_age_secs, 10_800);
    assert_eq!(config.image_count_warn, 300);
    assert_eq!(config.image_inspect_batch.get(), 100);
    assert_eq!(config.image_job_min_age_secs, 3600);
    let error =
        HostConfig::parse(&format!("{CFG}\n[images]\nkeep_base_versions = 0\n")).unwrap_err();
    assert!(error.to_string().contains("images.keep_base_versions"));
}

#[test]
fn keep_versions_below_one_is_refused() {
    assert_eq!(HostConfig::parse(CFG).unwrap().image_keep_versions, 2);
    assert_eq!(
        HostConfig::parse(&format!("{CFG}\n[images]\nkeep_versions = 3\n"))
            .unwrap()
            .image_keep_versions,
        3
    );
    let mut old = toml::Value::try_from(HostConfig::parse(CFG).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("image_keep_versions");
    assert_eq!(old.try_into::<HostConfig>().unwrap().image_keep_versions, 2);
    let error = HostConfig::parse(&format!("{CFG}\n[images]\nkeep_versions = 0\n"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("images.keep_versions") && error.contains("above zero"),
        "{error}"
    );
}

#[test]
fn image_sweep_intervals_are_positive_durations() {
    let input = |settings: &str| format!("{settings}\n{CFG}");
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
    let mut snapshot = serde_json::to_value(&config).unwrap();
    assert_eq!(snapshot["image_sweep_interval"], "11m");
    assert_eq!(snapshot["image_job_min_age"], "2h");
    assert_eq!(snapshot["image_prepared_min_age"], "3h");
    assert_eq!(snapshot["image_teardown_grace"], "3m");
    assert_eq!(
        serde_json::from_value::<HostConfig>(snapshot.clone())
            .unwrap()
            .image_sweep_interval_secs,
        660
    );
    snapshot["image_sweep_interval"] = 660.into();
    assert!(serde_json::from_value::<HostConfig>(snapshot).is_err());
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
    let default = HostConfig::parse(CFG).unwrap();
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
    let config = HostConfig::parse(&format!("{CFG}\n[tools]\nmax_size = '10GiB'\n")).unwrap();
    assert_eq!(
        toml::Value::try_from(config).unwrap()["tools"]["max_size_bytes"].as_integer(),
        Some(10_i64 * 1024 * 1024 * 1024)
    );
    for size in ["0", "lots"] {
        let error = HostConfig::parse(&format!("{CFG}\n[tools]\nmax_size = '{size}'\n"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("tools.max_size"), "{error}");
    }
}

// r[verify jobs.privilege-consent]
#[test]
fn privileged_jobs_are_off_by_default_and_in_the_host_example() {
    assert!(!HostConfig::parse(CFG).unwrap().allow_privileged);
    assert!(!HostConfig::parse(example_toml()).unwrap().allow_privileged);
    let config = HostConfig::parse(&format!("allow_privileged = true\n{CFG}")).unwrap();
    assert!(config.allow_privileged);
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut().unwrap().remove("allow_privileged");
    assert!(!old.try_into::<HostConfig>().unwrap().allow_privileged);
}

fn refused(text: &str) -> ConfigError {
    HostConfig::parse(text).unwrap_err()
}
