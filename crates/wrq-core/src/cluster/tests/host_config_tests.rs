use crate::host_config::{ConfigError, ForgejoScope, HostConfig};

#[test]
fn aging_reservation_durations_must_be_positive_and_use_duration_units() {
    for invalid in [
        "reserve_after='0s'",
        "reserve_max='bad'",
        "reserve_max='18446744073709551615s'",
    ] {
        let error = HostConfig::parse(&format!("{PVE}\n[admission]\n{invalid}\n")).unwrap_err();
        assert!(error.to_string().contains("admission.reserve_"));
    }
}

#[test]
fn image_build_quota_defaults_and_overrides() {
    let base = "[cpus]\ngeneral=[0]\ntla=[]\n[memory]\ntotal='16GiB'\nreserve='1GiB'\n";
    let build = |extra: &str| crate::HostConfig::parse(&format!("{base}{extra}"));
    assert_eq!(
        build("").unwrap().build,
        crate::BuildQuota {
            cpus: 4,
            memory_mib: 8192
        }
    );
    assert_eq!(
        build("[build]\ncpus=2\nmemory='3GiB'\n").unwrap().build,
        crate::BuildQuota {
            cpus: 2,
            memory_mib: 3072
        }
    );
    for invalid in ["cpus=0", "memory='0MiB'", "time_cap='1m'", "memory='bad'"] {
        build(&format!("[build]\n{invalid}\n")).unwrap_err();
    }
}

#[test]
fn a_scratch_dir_is_parsed_and_must_be_absolute() {
    let config = HostConfig::parse(&format!(
        "{PVE}\n[storage]\nscratch_dir = '/srv/ci/scratch'\n"
    ))
    .unwrap();
    assert_eq!(
        config.storage.scratch_dir.as_deref(),
        Some(std::path::Path::new("/srv/ci/scratch"))
    );
    let error =
        HostConfig::parse(&format!("{PVE}\n[storage]\nscratch_dir = 'relative'\n")).unwrap_err();
    assert!(error.to_string().contains("storage.scratch_dir"));
}

#[test]
fn log_directory_defaults_and_accepts_only_absolute_host_paths() {
    let logs =
        |s| serde_json::to_value(HostConfig::parse(s).unwrap()).unwrap()["logs"]["dir"].clone();
    assert_eq!(logs(PVE), "/dev/shm/wrq");
    assert_eq!(
        logs(&format!("{PVE}\n[logs]\ndir = '/var/log-tmpfs/wrq'\n")),
        "/var/log-tmpfs/wrq"
    );
    assert!(
        HostConfig::parse(&format!("{PVE}\n[logs]\ndir = 'relative'\n"))
            .unwrap_err()
            .to_string()
            .contains("logs.dir")
    );
}

#[test]
fn a_host_without_scratch_dir_is_unchanged() {
    assert_eq!(HostConfig::parse(PVE).unwrap().storage.scratch_dir, None);
}
use crate::job::{JobKind, Side, Size};

fn pve_toml() -> &'static str {
    include_str!("../../../../../examples/mgr-host/host.toml")
}

const PVE: &str = r#"
[cpus]
tla = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]
general = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]

[memory]
total = "125GiB"
reserve = "5GiB"
"#;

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

#[test]
fn named_forges_validate_the_table_and_kind() {
    let section = "\n[forges.first]\nkind = 'forgejo'\napi_url = 'http://first.invalid/api/v1'\nrepositories = ['owner/repo']\ntoken_file = '/unused'\n";
    let second = section.replace("first", "second");
    let config = HostConfig::parse(&format!("{PVE}{section}{second}")).unwrap();
    assert_eq!(config.forges.len(), 2);
    assert!(config.only_forgejo().is_none());
    for (name, url) in [
        ("first", "http://first.invalid/api/v1"),
        ("second", "http://second.invalid/api/v1"),
    ] {
        assert_eq!(config.forges[name].as_forgejo().unwrap().api_url, url);
    }

    for (tail, expected) in [
        ("\n[forgejo]\n".into(), "[forges.<name>]"),
        (
            "\n[forges.first]\nkind = 'gitlab'\n".into(),
            "kind `gitlab`: `job_label` is required",
        ),
        (
            format!("{section}app_key_file='/unused/app.pem'\n"),
            "forges.first`: kind `forgejo`: unknown field `app_key_file`",
        ),
        ("\n[forges.first]\nkind = 'other'\n".into(), "unknown kind"),
        ("\n[forges.first]\n".into(), "`kind` must name a forge kind"),
        (
            format!("{section}github_only = true\n"),
            "forges.first`: kind `forgejo`: unknown field `github_only`",
        ),
    ] {
        assert!(refused(&format!("{PVE}{tail}"))
            .to_string()
            .contains(expected));
    }
}

const GITHUB: &str = "\n[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused/github'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\n";
const GITHUB_APP: &str = "\n[forges.enterprise]\nkind='github'\napi_url='https://github.example.invalid/api/v3/'\norganization='example-org'\napp_id=42\ninstallation_id=43\napp_key_file='/unused/app.pem'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\nnetwork='ci'\ncpu_values=[2,4]\nmemory_values_gib=[4,8]\ndefault_cpus=2\ndefault_memory_gib=4\nci_cap='30m'\ngrace='1m'\nfreeze_cap_secs=90\n";

#[test]
fn github_forge_retains_two_named_configs_without_masking_forgejo() {
    use crate::{ForgeConfig, GithubAuth, GithubScope};
    let mut config = HostConfig::parse(&format!("{PVE}{GITHUB}{GITHUB_APP}{FORGEJO}")).unwrap();
    let ForgeConfig::Github(cloud) = &config.forges["cloud"] else {
        panic!("expected GitHub settings");
    };
    assert_eq!(cloud.api_url, "https://api.github.com");
    assert_eq!(cloud.default_cpus.get(), 4);
    assert_eq!(cloud.default_memory_gib.get(), 8);
    assert_eq!(cloud.ci_cap_secs, 10800);
    assert_eq!(cloud.grace_secs, 120);
    assert_eq!(cloud.freeze_cap_secs.get(), 120);
    assert_eq!(cloud.auth, GithubAuth::TokenFile("/unused/github".into()));
    assert_eq!(
        cloud.scope,
        GithubScope::Repositories(vec!["owner/repo".into()])
    );
    assert_eq!(
        config.forges["cloud"].image_names().collect::<Vec<_>>(),
        ["example.invalid/actions-runner:current"]
    );
    let ForgeConfig::Github(enterprise) = &config.forges["enterprise"] else {
        panic!("expected GitHub App settings");
    };
    assert_eq!(enterprise.api_url, "https://github.example.invalid/api/v3");
    assert_eq!(enterprise.default_cpus.get(), 2);
    assert_eq!(enterprise.default_memory_gib.get(), 4);
    assert_eq!(enterprise.ci_cap_secs, 1800);
    assert_eq!(enterprise.grace_secs, 60);
    assert_eq!(enterprise.freeze_cap_secs.get(), 90);
    assert_eq!(enterprise.network.as_deref(), Some("ci"));
    assert_eq!(
        enterprise.scope,
        GithubScope::Organization("example-org".into())
    );
    assert!(
        matches!(&enterprise.auth, GithubAuth::App { app_id, installation_id, app_key_file } if app_id.get() == 42 && installation_id.get() == 43 && app_key_file == std::path::Path::new("/unused/app.pem"))
    );
    assert!(config.forgejo_mut("cloud").is_none());
    assert_eq!(
        config.only_forgejo().unwrap(),
        config.forges["forgejo"].as_forgejo().unwrap()
    );
    let single = HostConfig::parse(&format!("{PVE}{GITHUB}")).unwrap();
    assert!(single.only_forgejo().is_none());
    let stored = serde_json::to_string(&config).unwrap();
    let restored: HostConfig = serde_json::from_str(&stored).unwrap();
    assert_eq!(restored.forges, config.forges);
}

#[test]
fn github_forge_ledger_keeps_the_predecessors_forgejo_map_readable() {
    #[derive(serde::Deserialize)]
    struct PreGithubLedger {
        config: PreGithubConfig,
    }
    // The immediate predecessor ignored unknown HostConfig fields, but required
    // every value in this field to decode as ForgejoConfig.
    #[derive(serde::Deserialize)]
    struct PreGithubConfig {
        forges: std::collections::BTreeMap<String, crate::ForgejoConfig>,
    }
    let config = HostConfig::parse(&format!("{PVE}{FORGEJO}{GITHUB}{GITHUB_APP}")).unwrap();
    let stored = serde_json::to_vec(&crate::Ledger::new(config.clone())).unwrap();
    let old: PreGithubLedger = serde_json::from_slice(&stored).unwrap();
    assert_eq!(old.config.forges.len(), 1);
    assert_eq!(
        &old.config.forges["forgejo"],
        config.forges["forgejo"].as_forgejo().unwrap()
    );
    let restored: crate::Ledger = serde_json::from_slice(&stored).unwrap();
    assert_eq!(restored.config(), &config);
}

#[test]
fn github_forge_refuses_invalid_keys_without_printing_values() {
    for (tail, key) in [
        ("registration_file='/unused'", "registration_file"),
        ("config_dir='/unused'", "config_dir"),
        ("docker_socket='/unused'", "docker_socket"),
        ("scope='instance'", "scope"),
        ("token='REDACT-ME'", "token"),
        ("app_key='REDACT-ME'", "app_key"),
        ("job_image='unused'", "job_image"),
        ("freeze_ready=[]", "freeze_ready"),
        ("unknown=true", "unknown"),
    ] {
        let error = refused(&format!("{PVE}{GITHUB}{tail}\n")).to_string();
        for part in ["forges.cloud", "github", &format!("`{key}`")] {
            assert!(error.contains(part), "{error}");
        }
        assert!(!error.contains("REDACT-ME"));
    }
}

#[test]
fn github_forge_refuses_invalid_values_without_printing_them() {
    let config = |key, value| {
        let given = format!("{key}={value}");
        if let Some(original) = GITHUB
            .lines()
            .find(|line| line.starts_with(&format!("{key}=")))
        {
            GITHUB.replace(original, &given)
        } else {
            format!("{GITHUB}{given}\n")
        }
    };
    for (section, key) in [
        (config("api_url", "'not a URL REDACT-ME'"), "api_url"),
        (
            config("api_url", "'https://user:REDACT-ME@api.example.invalid/'"),
            "api_url",
        ),
        (
            config("api_url", "'https://api.example.invalid/?token=REDACT-ME'"),
            "api_url",
        ),
        (config("api_url", "'ftp://api.example.invalid/'"), "api_url"),
        (config("token_file", "'REDACT-ME'"), "token_file"),
        (config("token_file", "{ value='REDACT-ME' }"), "token_file"),
        (config("repositories", "[]"), "repositories"),
        (
            config("repositories", "['owner/repo/more']"),
            "repositories",
        ),
        (config("repositories", "['/name']"), "repositories"),
        (config("repositories", "['owner/..']"), "repositories"),
        (config("organization", "'also-configured'"), "repositories"),
        (config("job_label", "''"), "job_label"),
        (config("image", "'two words'"), "image"),
        (config("cpu_values", "[0]"), "cpu_values"),
        (config("memory_values_gib", "[0]"), "memory_values_gib"),
        (config("default_cpus", "0"), "default_cpus"),
        (config("default_memory_gib", "0"), "default_memory_gib"),
        (config("freeze_cap_secs", "0"), "freeze_cap_secs"),
        (config("ci_cap", "'0s'"), "ci_cap"),
        (config("grace", "'REDACT-ME'"), "grace"),
        (config("extra_hosts", "['two words']"), "extra_hosts"),
        (config("ca_file", "''"), "ca_file"),
        (config("app_id", "42"), "token_file"),
        (
            GITHUB.replace("token_file='/unused/github'", "token='REDACT-ME'"),
            "token",
        ),
        (
            GITHUB.replace("token_file='/unused/github'", ""),
            "token_file",
        ),
        (GITHUB.replace("job_label='wrq-ci'", ""), "job_label"),
        (
            GITHUB.replace("image='example.invalid/actions-runner:current'", ""),
            "image",
        ),
        (
            GITHUB_APP.replace("app_key_file='/unused/app.pem'", "app_key_file='REDACT-ME'"),
            "app_key_file",
        ),
        (GITHUB_APP.replace("app_id=42", "app_id=0"), "app_id"),
        (
            GITHUB_APP.replace("organization='example-org'", "organization='bad org'"),
            "organization",
        ),
    ] {
        let name = if section.contains("[forges.cloud]") {
            "cloud"
        } else {
            "enterprise"
        };
        let error = refused(&format!("{PVE}{section}")).to_string();
        assert!(
            error.contains(&format!("`forges.{name}`: kind `github`: `{key}`")),
            "{error}"
        );
        assert!(!error.contains("REDACT-ME"), "{key}");
    }
}

#[test]
fn github_forge_refuses_a_duplicate_name() {
    let error = refused(&format!("{PVE}{GITHUB}{GITHUB}")).to_string();
    assert!(
        error.contains("cloud") && error.contains("duplicate"),
        "{error}"
    );
}

#[test]
fn invalid_forgejo_values_name_the_second_table_and_key() {
    let instance = "\n[forges.second]\nkind='forgejo'\napi_url='http://second.invalid'\ntoken_file='/unused'\nscope='instance'\n";
    for (setting, key) in [
        ("repositories=[]", "repositories"),
        ("poll_interval_secs=0", "poll_interval_secs"),
        ("cpu_values=[0]", "cpu_values"),
        ("default_memory_gib=0", "default_memory_gib"),
        ("extra_hosts=['two words']", "extra_hosts"),
        ("ca_file=''", "ca_file"),
        ("ci_cap='0s'", "ci_cap"),
        ("grace='soon'", "grace"),
    ] {
        let error = refused(&format!("{PVE}{FORGEJO}{instance}{setting}\n")).to_string();
        assert!(
            error.contains(&format!("`forges.second`: `{key}`"))
                || error.contains(&format!("`forges.second.{key}`")),
            "{error}"
        );
    }
}

#[test]
fn forgejo_config_defaults_the_poll_interval() {
    let config = HostConfig::parse(&format!("{PVE}\n[forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://forgejo/api/v1/\"\nrepositories = [\"owner/repo\"]\ntoken_file = \"/run/secrets/forgejo\"\n")).unwrap();
    let forgejo = config.only_forgejo().unwrap();
    assert_eq!(forgejo.poll_interval_secs, 2);
    assert_eq!(forgejo.repositories, ["owner/repo"]);
    assert_eq!(forgejo.token_file, "/run/secrets/forgejo");
    // The API address is written with or without a trailing slash and kept without one.
    assert_eq!(forgejo.api_url, "http://forgejo/api/v1");
}

const FORGEJO: &str = "\n[forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://forgejo/api/v1/\"\nrepositories = [\"owner/repo\"]\ntoken_file = \"/token\"\n";

#[test]
fn pool_forgejo_named_registration_is_not_a_path() {
    for path in ["", "../card", "/secrets/card"] {
        let error = refused(&format!("{PVE}{FORGEJO}registration_secret={path:?}\n"));
        assert!(error
            .to_string()
            .contains("`registration_secret` must be a name"));
    }
}

#[test]
fn forgejo_ci_fields_default_above_container_and_tla_jobs() {
    let forgejo = HostConfig::parse(&format!("{PVE}{FORGEJO}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(forgejo.cpu_values, [1, 2, 4, 8, 16]);
    assert_eq!(forgejo.memory_values_gib, [2, 4, 8, 16, 32]);
    assert_eq!((forgejo.default_cpus, forgejo.default_memory_gib), (4, 8));
    assert!(forgejo.priority > JobKind::Container.default_priority());
    assert!(forgejo.priority > JobKind::Tla.default_priority());
    assert_eq!(
        (forgejo.ci_cap_secs, forgejo.grace_secs),
        (3 * 3600, 2 * 60)
    );
    assert_eq!(forgejo.image, "code.forgejo.org/forgejo/runner:13.2.0");
    assert_eq!(forgejo.registration_file, "/etc/wrq/forgejo/registration");
    assert_eq!(forgejo.job_label, None);
    assert_eq!(forgejo.job_image, "docker.io/library/node:lts-trixie");
    assert_eq!(forgejo.config_dir, "/var/lib/wrq/forgejo");
}

#[test]
fn forgejo_sizing_config_is_checked() {
    let extra = "cpu_values = [2, 6]\nmemory_values_gib = [3, 9]\ndefault_cpus = 6\ndefault_memory_gib = 9\n";
    let config = HostConfig::parse(&format!("{PVE}{FORGEJO}{extra}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!((config.default_cpus, config.default_memory_gib), (6, 9));
    let independent = HostConfig::parse(&format!(
        "{PVE}{FORGEJO}cpu_values = []\ndefault_cpus = 3\n"
    ))
    .unwrap()
    .only_forgejo()
    .unwrap()
    .clone();
    assert_eq!(independent.default_cpus, 3);
    assert!(matches!(
        refused(&format!("{PVE}{FORGEJO}cpu_values = [0, 4]\n")),
        ConfigError::InvalidForge { reason, .. } if reason.starts_with("`cpu_values`")
    ));
    assert!(matches!(
        refused(&format!("{PVE}{FORGEJO}default_cpus = 0\n")),
        ConfigError::InvalidForge { reason, .. } if reason.starts_with("`default_cpus`")
    ));
}

#[test]
fn forgejo_ci_fields_can_be_set_and_are_checked() {
    let set = "priority = 300\nci_cap = \"45m\"\ngrace = \"30s\"\nimage = \"runner:1\"\nregistration_file = \"/r\"\nconfig_dir = \"/c\"\n";
    let forgejo = HostConfig::parse(&format!("{PVE}{FORGEJO}{set}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(
        (forgejo.priority, forgejo.ci_cap_secs, forgejo.grace_secs),
        (300, 45 * 60, 30)
    );
    assert_eq!(
        (&*forgejo.image, &*forgejo.registration_file),
        ("runner:1", "/r")
    );
    assert_eq!(forgejo.config_dir, "/c");
    assert!(matches!(
        refused(&format!("{PVE}{FORGEJO}ci_cap = \"0s\"\n")),
        ConfigError::InvalidForge { reason, .. } if reason.starts_with("`ci_cap`")
    ));
    assert!(matches!(
        refused(&format!("{PVE}{FORGEJO}grace = \"soon\"\n")),
        ConfigError::Unit { field, .. } if field == "forges.forgejo.grace"
    ));
}

#[test]
fn a_snapshot_from_before_the_ci_fields_still_reads() {
    let config = HostConfig::parse(&format!("{PVE}{FORGEJO}")).unwrap();
    let mut old = toml::Value::try_from(config.clone()).unwrap();
    assert_eq!(old.clone().try_into::<HostConfig>().unwrap(), config);
    let table = old.as_table_mut().unwrap();
    let mut forges = table.remove("forges").unwrap();
    let single = forges.as_table_mut().unwrap().remove("forgejo").unwrap();
    let forgejo = table
        .entry("forgejo".to_owned())
        .or_insert(single)
        .as_table_mut()
        .unwrap();
    for key in [
        "cpu_values",
        "memory_values_gib",
        "default_cpus",
        "default_memory_gib",
        "priority",
        "ci_cap_secs",
        "grace_secs",
        "image",
        "registration_file",
        "config_dir",
    ] {
        forgejo.remove(key).unwrap();
    }
    assert_eq!(old.try_into::<HostConfig>().unwrap(), config);
    let mut empty = serde_json::to_value(config).unwrap();
    empty.as_object_mut().unwrap().remove("forges").unwrap();
    empty["forgejo"] = serde_json::Value::Null;
    assert!(serde_json::from_value::<HostConfig>(empty)
        .unwrap()
        .forges
        .is_empty());
}

#[test]
fn the_pve_layout_reads_with_its_sizes() {
    let config = HostConfig::parse(pve_toml()).unwrap();
    assert_eq!(config.home(Side::Tla), (4..=15).collect::<Vec<_>>());
    assert_eq!(config.home(Side::General), (16..=31).collect::<Vec<_>>());
    assert_eq!(config.total_memory_mib(), 125 * 1024);
    assert_eq!(config.reserve_memory_mib(), 5 * 1024);
    assert_eq!(config.usable_memory_mib(), 120 * 1024);

    let small = config.size(Size::Small);
    assert_eq!(
        (
            small.cpus,
            small.memory_mib,
            small.time_cap_secs,
            small.may_borrow
        ),
        (4, 15 * 1024, 5 * 60, false)
    );
    let medium = config.size(Size::Medium);
    assert_eq!(
        (
            medium.cpus,
            medium.memory_mib,
            medium.time_cap_secs,
            medium.may_borrow
        ),
        (8, 30 * 1024, 30 * 60, false)
    );
    let big = config.size(Size::Big);
    assert_eq!(
        (big.cpus, big.memory_mib, big.time_cap_secs, big.may_borrow),
        (12, 70 * 1024, 3 * 3600, false)
    );
}

#[test]
fn a_size_table_overrides_only_the_fields_it_names() {
    let config = HostConfig::parse(&format!(
        "{PVE}\n[sizes.big]\ncpus = 12\ntime_cap = \"2h\"\nmemory = \"60GiB\"\nmay_borrow = true\n"
    ))
    .unwrap();
    let big = config.size(Size::Big);
    assert_eq!(
        (big.cpus, big.memory_mib, big.time_cap_secs, big.may_borrow),
        (12, 60 * 1024, 7200, true)
    );
    assert_eq!(config.size(Size::Small).cpus, 4);
}

#[test]
fn cpu_lists_are_sorted_whatever_order_they_are_written_in() {
    let config = HostConfig::parse(
        "[cpus]\ntla = [3, 1]\ngeneral = [9, 0]\n[memory]\ntotal = \"8GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    assert_eq!(config.home(Side::Tla), [1, 3]);
    assert_eq!(config.home(Side::General), [0, 9]);
}

#[test]
fn a_cpu_listed_in_both_lists_or_twice_is_refused() {
    let both = PVE.replace("general = [0,", "general = [16, 0,");
    assert!(matches!(refused(&both), ConfigError::CpuListedTwice(16)));
    let twice = PVE.replace("general = [0,", "general = [0, 0,");
    assert!(matches!(refused(&twice), ConfigError::CpuListedTwice(0)));
}

#[test]
fn a_reserve_that_leaves_no_memory_is_refused() {
    let error = refused(&PVE.replace("reserve = \"5GiB\"", "reserve = \"125GiB\""));
    assert!(matches!(
        error,
        ConfigError::ReserveTooLarge {
            total_mib: 128_000,
            reserve_mib: 128_000
        }
    ));
}

#[test]
fn a_malformed_unit_names_the_key_that_holds_it() {
    let error = refused(&PVE.replace("125GiB", "125"));
    assert!(error
        .to_string()
        .starts_with("host config `memory.total`: `125` is not a memory size"));
    let error = refused(&format!("{PVE}\n[sizes.small]\ntime_cap = \"5 min\"\n"));
    assert!(error.to_string().contains("`sizes.small.time_cap`"));
    let error = refused(&format!("{PVE}\n[sizes.medium]\nmemory = \"lots\"\n"));
    assert!(error.to_string().contains("`sizes.medium.memory`"));
    let error = refused(&PVE.replace("reserve = \"5GiB\"", "reserve = \"5\""));
    assert!(error.to_string().contains("`memory.reserve`"));
}

#[test]
fn a_size_of_no_cpus_or_no_memory_is_refused() {
    let error = refused(&format!("{PVE}\n[sizes.big]\ncpus = 0\n"));
    assert_eq!(
        error.to_string(),
        "host config `sizes.big.cpus` must be above zero"
    );
    let error = refused(&format!("{PVE}\n[sizes.small]\nmemory = \"0MiB\"\n"));
    assert_eq!(
        error.to_string(),
        "host config `sizes.small.memory` must be above zero"
    );
}

#[test]
fn text_that_is_not_the_expected_toml_is_refused() {
    assert!(matches!(refused("this is not toml"), ConfigError::Toml(_)));
    assert!(matches!(
        refused("[cpus]\ntla = []\ngeneral = []\n"),
        ConfigError::Toml(_)
    ));
    let unknown = format!("{PVE}\n[sizes.huge]\ncpus = 32\n");
    assert!(matches!(refused(&unknown), ConfigError::Toml(_)));
    assert!(refused("x")
        .to_string()
        .starts_with("the host config is not valid"));
}

#[test]
fn the_reserve_error_names_both_numbers() {
    let message = refused(&PVE.replace("reserve = \"5GiB\"", "reserve = \"200GiB\"")).to_string();
    assert_eq!(
        message,
        "the memory reserve (204800 MiB) must be below the host's memory (128000 MiB)"
    );
}

#[test]
fn contact_times_default_to_30_seconds_2_minutes_and_10_minutes() {
    let contact = HostConfig::parse(PVE).unwrap().contact;
    assert_eq!(
        (
            contact.silent_after_secs,
            contact.down_after_secs,
            contact.lost_grace_secs
        ),
        (30, 120, 600)
    );
    let example = HostConfig::parse(pve_toml()).unwrap();
    assert_eq!(example.contact, contact);
}

#[test]
fn a_contact_table_overrides_only_the_times_it_names() {
    let config = HostConfig::parse(&format!("{PVE}\n[contact]\ndown_after = \"5m\"\n")).unwrap();
    assert_eq!(config.contact.silent_after_secs, 30);
    assert_eq!(config.contact.down_after_secs, 300);
    assert_eq!(config.contact.lost_grace_secs, 600);
    let config = HostConfig::parse(&format!(
        "{PVE}\n[contact]\nsilent_after = \"10s\"\nlost_grace = \"1h\"\n"
    ))
    .unwrap();
    assert_eq!(config.contact.silent_after_secs, 10);
    assert_eq!(config.contact.lost_grace_secs, 3600);
}

#[test]
fn a_bad_contact_time_names_its_key() {
    let error = refused(&format!("{PVE}\n[contact]\nsilent_after = \"0s\"\n"));
    assert_eq!(
        error.to_string(),
        "host config `contact.silent_after` must be above zero"
    );
    assert!(refused(&format!("{PVE}\n[contact]\ndown_after = \"0m\"\n"))
        .to_string()
        .contains("`contact.down_after`"));
    assert!(refused(&format!("{PVE}\n[contact]\nlost_grace = \"0h\"\n"))
        .to_string()
        .contains("`contact.lost_grace`"));
    let error = refused(&format!("{PVE}\n[contact]\nlost_grace = \"soon\"\n"));
    assert!(error.to_string().contains("`contact.lost_grace`"));
    assert!(matches!(
        refused(&format!("{PVE}\n[contact]\nsilent = \"1s\"\n")),
        ConfigError::Toml(_)
    ));
}

#[test]
fn a_snapshot_saved_before_the_contact_times_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("contact");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.contact, HostConfig::parse(PVE).unwrap().contact);
}

#[test]
fn history_limits_default_to_fifty_runs_and_one_gibibyte() {
    let history = HostConfig::parse(PVE).unwrap().history;
    assert_eq!((history.keep_runs, history.max_disk_mib), (50, 1024));
    assert_eq!(history.max_bytes(), 1 << 30);
    let example = HostConfig::parse(pve_toml()).unwrap();
    assert_eq!(example.history, history);
}

#[test]
fn a_history_table_overrides_only_the_limits_it_names() {
    let config = HostConfig::parse(&format!("{PVE}\n[history]\nkeep_runs = 5\n")).unwrap();
    assert_eq!(
        (config.history.keep_runs, config.history.max_disk_mib),
        (5, 1024)
    );
    let config = HostConfig::parse(&format!("{PVE}\n[history]\nmax_disk = \"256MiB\"\n")).unwrap();
    assert_eq!(
        (config.history.keep_runs, config.history.max_disk_mib),
        (50, 256)
    );
}

#[test]
fn a_bad_history_limit_names_its_key() {
    assert_eq!(
        refused(&format!("{PVE}\n[history]\nkeep_runs = 0\n")).to_string(),
        "host config `history.keep_runs` must be above zero"
    );
    assert!(refused(&format!("{PVE}\n[history]\nmax_disk = \"0MiB\"\n"))
        .to_string()
        .contains("`history.max_disk`"));
    assert!(refused(&format!("{PVE}\n[history]\nmax_disk = \"lots\"\n"))
        .to_string()
        .contains("`history.max_disk`"));
}

#[test]
fn a_snapshot_saved_before_the_history_limits_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("history");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.history, HostConfig::parse(PVE).unwrap().history);
}

#[test]
fn disk_write_device_and_warning_default_and_validate() {
    let base = "[cpus]\ngeneral=[0]\ntla=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    let default = HostConfig::parse(base).unwrap();
    assert_eq!(default.disk.device, None);
    assert_eq!(default.disk.daily_write_warn, 6);
    let configured = HostConfig::parse(&format!(
        "{base}\n[disk]\ndevice='nvme0n1'\ndaily_write_warn=8\n"
    ))
    .unwrap();
    assert_eq!(configured.disk.device.as_deref(), Some("nvme0n1"));
    assert_eq!(configured.disk.daily_write_warn, 8);
    for bad in ["../sda", "/dev/sda", "", ".", "a/b"] {
        assert!(HostConfig::parse(&format!("{base}\n[disk]\ndevice='{bad}'\n")).is_err());
    }
}

#[test]
fn the_disk_floor_defaults_to_the_larger_of_fifty_gibibytes_and_ten_percent() {
    let disk = HostConfig::parse(PVE).unwrap().disk;
    assert_eq!((disk.min_free_mib, disk.min_free_percent), (50 * 1024, 10));
    // A 100 GiB filesystem: 10% is 10 GiB, so the 50 GiB floor wins; on 1 TiB 10% wins.
    assert_eq!(disk.floor_bytes(100 << 30), 50 << 30);
    assert_eq!(disk.floor_bytes(1 << 40), (1 << 40) / 10);
    let example = HostConfig::parse(pve_toml()).unwrap();
    assert_eq!(example.disk, disk);
}

#[test]
fn disk_storage_mounts_are_configured_for_host_path_attribution() {
    let config = HostConfig::parse(&format!("{PVE}\n[disk]\nstorage_mounts = [{{host = '/var/lib/containers', container = '/host-storage'}}]\n")).unwrap();
    let disk = toml::Value::try_from(config.disk).unwrap();
    assert_eq!(
        disk["storage_mounts"][0]["host"].as_str(),
        Some("/var/lib/containers")
    );
    assert_eq!(
        disk["storage_mounts"][0]["container"].as_str(),
        Some("/host-storage")
    );
    for mounts in [
        "[{host='relative', container='/mnt'}]",
        "[{host='/data/../escape', container='/mnt'}]",
        "[{host='/data', container='relative'}]",
        "[{host='/data', container='/a'}, {host='/data', container='/b'}]",
        "[{host='/data', container='/a'}, {host='/other', container='/a'}]",
    ] {
        assert!(HostConfig::parse(&format!("{PVE}\n[disk]\nstorage_mounts = {mounts}\n")).is_err());
    }
    assert!(HostConfig::parse(PVE)
        .unwrap()
        .disk
        .storage_mounts
        .is_empty());
}

#[test]
fn a_disk_table_overrides_only_the_limits_it_names() {
    let config = HostConfig::parse(&format!("{PVE}\n[disk]\nmin_free = \"20GiB\"\n")).unwrap();
    assert_eq!(
        (config.disk.min_free_mib, config.disk.min_free_percent),
        (20 * 1024, 10)
    );
    let config = HostConfig::parse(&format!("{PVE}\n[disk]\nmin_free_percent = 25\n")).unwrap();
    assert_eq!(
        (config.disk.min_free_mib, config.disk.min_free_percent),
        (50 * 1024, 25)
    );
}

#[test]
fn a_bad_disk_limit_names_its_key() {
    assert_eq!(
        refused(&format!("{PVE}\n[disk]\nmin_free = \"0GiB\"\n")).to_string(),
        "host config `disk.min_free` must be above zero"
    );
    assert!(refused(&format!("{PVE}\n[disk]\nmin_free = \"lots\"\n"))
        .to_string()
        .contains("`disk.min_free`"));
    assert_eq!(
        refused(&format!("{PVE}\n[disk]\nmin_free_percent = 101\n")).to_string(),
        "host config `disk.min_free_percent` must be at most 100"
    );
}

#[test]
fn a_snapshot_saved_before_the_disk_floor_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(PVE).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("disk");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.disk, HostConfig::parse(PVE).unwrap().disk);
}

#[test]
fn the_container_memory_cap_is_off_by_default_and_in_the_pve_example_at_8_gib() {
    assert_eq!(
        HostConfig::parse(PVE).unwrap().container_memory_cap_mib(),
        None
    );
    let capped =
        HostConfig::parse(&format!("{PVE}\n[container]\nmemory_cap = \"8GiB\"\n")).unwrap();
    assert_eq!(capped.container_memory_cap_mib(), Some(8192));
    let example = HostConfig::parse(pve_toml()).unwrap();
    assert_eq!(example.container_memory_cap_mib(), Some(8192));
}

#[test]
fn container_tla_lending_defaults_and_cap_are_checked() {
    let default = HostConfig::parse(PVE).unwrap();
    assert!(!default.may_borrow_tla);
    assert_eq!(default.borrow_tla_max_cpus, 0);
    let config = HostConfig::parse(&format!(
        "{PVE}\n[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n"
    ))
    .unwrap();
    assert!(config.may_borrow_tla);
    assert_eq!(config.borrow_tla_max_cpus, 2);
    let invalid = refused(&format!(
        "{PVE}\n[container]\nborrow_tla_max_cpus = 10000\n"
    ));
    assert!(matches!(invalid, ConfigError::InvalidBorrowTlaCap));
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut().unwrap().remove("may_borrow_tla");
    old.as_table_mut().unwrap().remove("borrow_tla_max_cpus");
    let old: HostConfig = old.try_into().unwrap();
    assert!(!old.may_borrow_tla);
    assert_eq!(old.borrow_tla_max_cpus, 0);
}

#[test]
fn a_bad_container_memory_cap_is_refused_naming_the_key() {
    let zero = refused(&format!("{PVE}\n[container]\nmemory_cap = \"0GiB\"\n"));
    assert!(matches!(zero, ConfigError::ZeroContainerCap), "{zero}");
    let bad = refused(&format!("{PVE}\n[container]\nmemory_cap = \"eight\"\n"));
    assert!(bad.to_string().contains("container.memory_cap"), "{bad}");
    assert!(HostConfig::parse(&format!("{PVE}\n[container]\nmemory = \"8GiB\"\n")).is_err());
}

#[test]
fn exclusive_container_memory_cap_is_optional_and_positive() {
    let capped = format!("{PVE}\n[container]\nmemory_cap='8GiB'\n");
    let config = HostConfig::parse(&capped).unwrap();
    let old: HostConfig = toml::Value::try_from(config).unwrap().try_into().unwrap();
    assert_eq!(old.exclusive_container_memory_cap_mib(), Some(8192));
    assert_eq!(
        HostConfig::parse(PVE)
            .unwrap()
            .exclusive_container_memory_cap_mib(),
        None
    );
    let config = HostConfig::parse(&format!(
        "exclusive_container_memory_cap_mib=65536\n{capped}"
    ))
    .unwrap();
    assert_eq!(config.exclusive_container_memory_cap_mib(), Some(65536));
    let zero = refused(&format!("exclusive_container_memory_cap_mib=0\n{PVE}"));
    assert!(
        matches!(zero, ConfigError::ZeroExclusiveContainerCap),
        "{zero}"
    );
}

#[test]
fn a_snapshot_without_the_cap_reads_as_none() {
    let config =
        HostConfig::parse(&format!("{PVE}\n[container]\nmemory_cap = \"8GiB\"\n")).unwrap();
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut()
        .unwrap()
        .remove("container_memory_cap_mib");
    assert_eq!(
        old.try_into::<HostConfig>()
            .unwrap()
            .container_memory_cap_mib(),
        None
    );
}

#[test]
fn forgejo_job_label_is_read_when_given() {
    let forgejo = HostConfig::parse(&format!("{PVE}{FORGEJO}job_label = \"wrq-ci\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(forgejo.job_label.as_deref(), Some("wrq-ci"));
}

#[test]
fn forgejo_reach_keys_default_to_none_and_are_read_when_given() {
    let none = HostConfig::parse(&format!("{PVE}{FORGEJO}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(
        (none.network, none.extra_hosts, none.ca_file),
        (None, vec![], None)
    );
    let given = HostConfig::parse(&format!(
        "{PVE}{FORGEJO}network = \"forgejo\"\nextra_hosts = [\"git.pve.local:host-gateway\"]\nca_file = \"/srv/ca.crt\"\n"
    ))
    .unwrap()
    .only_forgejo().unwrap().clone();
    assert_eq!(given.network.as_deref(), Some("forgejo"));
    assert_eq!(given.extra_hosts, ["git.pve.local:host-gateway"]);
    assert_eq!(given.ca_file.as_deref(), Some("/srv/ca.crt"));
    for bad in [
        "network = \"\"",
        "extra_hosts = [\"a b\"]",
        "ca_file = \"/x y\"",
    ] {
        assert!(matches!(
            refused(&format!("{PVE}{FORGEJO}{bad}\n")),
            ConfigError::InvalidForge { reason, .. } if reason.ends_with("values must be one word each")
        ));
    }
}

#[test]
fn forgejo_job_image_is_read_when_given() {
    let forgejo = HostConfig::parse(&format!("{PVE}{FORGEJO}job_image = \"img:1\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(forgejo.job_image, "img:1");
}

#[test]
fn the_pve_example_offers_ci_profiles_the_host_can_hold() {
    let config = HostConfig::parse(pve_toml()).unwrap();
    let forgejo = config.only_forgejo().unwrap();
    assert_eq!(forgejo.api_url, "https://git.example.com/api/v1");
    // The whole instance: no repository is listed, so every repository is served.
    assert_eq!(forgejo.scope, ForgejoScope::Instance);
    assert_eq!(forgejo.repositories, Vec::<String>::new());
    // Only a job that asks for `wrq-ci` goes to wrq, so the daemon runner keeps the rest.
    assert_eq!(forgejo.job_label.as_deref(), Some("wrq-ci"));
    assert_eq!(forgejo.network, None);
    assert!(forgejo.extra_hosts.is_empty());
    assert_eq!(forgejo.ca_file, None);
    // Every offered profile is admitted whole: a CPU count the general ids hold, and a memory the
    // container cap does not clamp (a clamped job would run with less than its label says).
    let cap_gib = u32::try_from(config.container_memory_cap_mib().unwrap() / 1024).unwrap();
    let general = u32::try_from(config.home(Side::General).len()).unwrap();
    assert!(forgejo.cpu_values.iter().all(|cpus| *cpus <= general));
    // The largest profile is the whole general set (the docs and the example comment say so).
    assert_eq!(forgejo.cpu_values.iter().max(), Some(&general));
    assert!(forgejo.memory_values_gib.iter().all(|gib| *gib <= cap_gib));
    assert!(forgejo.cpu_values.contains(&forgejo.default_cpus));
    assert!(forgejo
        .memory_values_gib
        .contains(&forgejo.default_memory_gib));
    // The files are Podman secrets `just runner-up` mounts (`WRQ_RUNNER_SECRETS`).
    assert_eq!(forgejo.token_file, "/run/secrets/wrq-forgejo-token");
    assert_eq!(
        forgejo.registration_file,
        "/run/secrets/wrq-forgejo-registration"
    );
}

const FORGEJO_BASE: &str = "\n[forges.forgejo]\nkind = 'forgejo'\napi_url = \"http://forgejo/api/v1\"\ntoken_file = \"/token\"\n";

#[test]
fn forgejo_scope_defaults_to_repositories_and_instance_takes_no_list() {
    let default = HostConfig::parse(&format!("{PVE}{FORGEJO}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(default.scope, ForgejoScope::Repositories);
    let instance = HostConfig::parse(&format!("{PVE}{FORGEJO_BASE}scope = \"instance\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(instance.scope, ForgejoScope::Instance);
    assert_eq!(instance.repositories, Vec::<String>::new());
    let listed = HostConfig::parse(&format!(
        "{PVE}{FORGEJO_BASE}scope = \"repositories\"\nrepositories = [\"owner/repo\"]\n"
    ))
    .unwrap()
    .only_forgejo()
    .unwrap()
    .clone();
    assert_eq!(listed.scope, ForgejoScope::Repositories);
}

#[test]
fn forgejo_scope_and_repositories_must_agree_and_the_message_names_the_key() {
    // The default scope needs the list: neither key is a refusal.
    let neither = refused(&format!("{PVE}{FORGEJO_BASE}"));
    assert!(neither
        .to_string()
        .contains("`forges.forgejo`: `repositories` is required"));
    // The instance scope refuses a list, an empty one included.
    for list in ["[\"owner/repo\"]", "[]"] {
        let both = refused(&format!(
            "{PVE}{FORGEJO_BASE}scope = \"instance\"\nrepositories = {list}\n"
        ));
        assert!(both
            .to_string()
            .contains("`forges.forgejo`: `repositories` is not allowed"));
    }
    assert!(matches!(
        refused(&format!("{PVE}{FORGEJO_BASE}scope = \"org\"\n")),
        ConfigError::InvalidForge { name, reason } if name == "forgejo" && reason.contains("unknown variant")
    ));
}

/// The caps of the default sizes: 5 min, 30 min, 3 h.
const SMALL_CAP_MS: u64 = 5 * 60 * 1000;
const MEDIUM_CAP_MS: u64 = 30 * 60 * 1000;
const BIG_CAP_MS: u64 = 3 * 60 * 60 * 1000;

#[test]
fn the_start_size_is_the_smallest_whose_cap_holds_the_last_run() {
    let config = HostConfig::parse(PVE).unwrap();
    // A job never seen before starts small.
    assert_eq!(config.start_size(None), Size::Small);
    assert_eq!(config.start_size(Some(0)), Size::Small);
    // Exactly at a cap fits it; one millisecond over moves to the next size.
    assert_eq!(config.start_size(Some(SMALL_CAP_MS)), Size::Small);
    assert_eq!(config.start_size(Some(SMALL_CAP_MS + 1)), Size::Medium);
    assert_eq!(config.start_size(Some(MEDIUM_CAP_MS)), Size::Medium);
    assert_eq!(config.start_size(Some(MEDIUM_CAP_MS + 1)), Size::Big);
    assert_eq!(config.start_size(Some(BIG_CAP_MS)), Size::Big);
    // A run longer than every cap still starts big, the largest there is.
    assert_eq!(config.start_size(Some(BIG_CAP_MS + 1)), Size::Big);
    assert_eq!(config.start_size(Some(u64::MAX)), Size::Big);
}

#[test]
fn the_history_factor_scales_the_last_run_before_the_caps_are_compared() {
    let config = HostConfig::parse(&format!("{PVE}[tla]\nhistory_factor = 2\n")).unwrap();
    assert_eq!(config.start_size(Some(SMALL_CAP_MS / 2)), Size::Small);
    assert_eq!(config.start_size(Some(SMALL_CAP_MS / 2 + 1)), Size::Medium);
    assert_eq!(config.start_size(Some(u64::MAX)), Size::Big);
}

#[test]
fn a_size_has_a_disk_cap_only_when_the_host_sets_one() {
    let config = HostConfig::parse(PVE).unwrap();
    assert_eq!(config.size(Size::Small).disk_cap_mib, None);
    let config = HostConfig::parse(&format!(
        "{PVE}\n[sizes.small]\ndisk_cap = \"20GiB\"\n[sizes.big]\ndisk_cap = \"150GiB\"\n"
    ))
    .unwrap();
    assert_eq!(config.size(Size::Small).disk_cap_mib, Some(20 * 1024));
    assert_eq!(config.size(Size::Medium).disk_cap_mib, None);
    assert_eq!(config.size(Size::Big).disk_cap_mib, Some(150 * 1024));
    let example = HostConfig::parse(pve_toml()).unwrap();
    let caps = [Size::Small, Size::Medium, Size::Big].map(|size| example.size(size).disk_cap_mib);
    assert_eq!(caps, [20, 60, 150].map(|gib| Some(gib * 1024)));
}

#[test]
fn a_zero_or_malformed_disk_cap_is_refused() {
    assert!(matches!(
        refused(&format!("{PVE}\n[sizes.medium]\ndisk_cap = \"0GiB\"\n")),
        ConfigError::ZeroSize {
            size: "medium",
            field: "disk_cap"
        }
    ));
    assert!(matches!(
        refused(&format!("{PVE}\n[sizes.medium]\ndisk_cap = \"lots\"\n")),
        ConfigError::Unit { .. }
    ));
}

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
    HostConfig::parse(include_str!("../../../../../examples/job-host/host.toml")).unwrap();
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
