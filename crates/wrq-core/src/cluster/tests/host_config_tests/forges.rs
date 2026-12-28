// Forges tests; included in the original test module.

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
