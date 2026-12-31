// Forgejo and sizes tests; included in the original test module.

#[test]
fn forgejo_job_label_is_read_when_given() {
    let forgejo = HostConfig::parse(&format!("{CFG}{FORGEJO}job_label = \"wrq-ci\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(forgejo.job_label.as_deref(), Some("wrq-ci"));
}

#[test]
fn forgejo_reach_keys_default_to_none_and_are_read_when_given() {
    let none = HostConfig::parse(&format!("{CFG}{FORGEJO}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(
        (none.network, none.extra_hosts, none.ca_file),
        (None, vec![], None)
    );
    let given = HostConfig::parse(&format!(
        "{CFG}{FORGEJO}network = \"forgejo\"\nextra_hosts = [\"git.example.test:host-gateway\"]\nca_file = \"/srv/ca.crt\"\n"
    ))
    .unwrap()
    .only_forgejo().unwrap().clone();
    assert_eq!(given.network.as_deref(), Some("forgejo"));
    assert_eq!(given.extra_hosts, ["git.example.test:host-gateway"]);
    assert_eq!(given.ca_file.as_deref(), Some("/srv/ca.crt"));
    for bad in [
        "network = \"\"",
        "extra_hosts = [\"a b\"]",
        "ca_file = \"/x y\"",
    ] {
        assert!(matches!(
            refused(&format!("{CFG}{FORGEJO}{bad}\n")),
            ConfigError::InvalidForge { reason, .. } if reason.ends_with("values must be one word each")
        ));
    }
}

#[test]
fn forgejo_job_image_is_read_when_given() {
    let forgejo = HostConfig::parse(&format!("{CFG}{FORGEJO}job_image = \"img:1\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(forgejo.job_image, "img:1");
}

#[test]
fn the_host_example_offers_ci_profiles_the_host_can_hold() {
    let config = HostConfig::parse(example_toml()).unwrap();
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
    let default = HostConfig::parse(&format!("{CFG}{FORGEJO}"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(default.scope, ForgejoScope::Repositories);
    let instance = HostConfig::parse(&format!("{CFG}{FORGEJO_BASE}scope = \"instance\"\n"))
        .unwrap()
        .only_forgejo()
        .unwrap()
        .clone();
    assert_eq!(instance.scope, ForgejoScope::Instance);
    assert_eq!(instance.repositories, Vec::<String>::new());
    let listed = HostConfig::parse(&format!(
        "{CFG}{FORGEJO_BASE}scope = \"repositories\"\nrepositories = [\"owner/repo\"]\n"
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
    let neither = refused(&format!("{CFG}{FORGEJO_BASE}"));
    assert!(neither
        .to_string()
        .contains("`forges.forgejo`: `repositories` is required"));
    // The instance scope refuses a list, an empty one included.
    for list in ["[\"owner/repo\"]", "[]"] {
        let both = refused(&format!(
            "{CFG}{FORGEJO_BASE}scope = \"instance\"\nrepositories = {list}\n"
        ));
        assert!(both
            .to_string()
            .contains("`forges.forgejo`: `repositories` is not allowed"));
    }
    assert!(matches!(
        refused(&format!("{CFG}{FORGEJO_BASE}scope = \"org\"\n")),
        ConfigError::InvalidForge { name, reason } if name == "forgejo" && reason.contains("unknown variant")
    ));
}

/// The caps of the default sizes: 5 min, 30 min, 3 h.
const SMALL_CAP_MS: u64 = 5 * 60 * 1000;
const MEDIUM_CAP_MS: u64 = 30 * 60 * 1000;
const BIG_CAP_MS: u64 = 3 * 60 * 60 * 1000;

// r[verify jobs.model-size]
#[test]
fn the_start_size_is_the_smallest_whose_cap_holds_the_last_run() {
    let config = HostConfig::parse(CFG).unwrap();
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
    let config = HostConfig::parse(&format!("{CFG}[tla]\nhistory_factor = 2\n")).unwrap();
    assert_eq!(config.start_size(Some(SMALL_CAP_MS / 2)), Size::Small);
    assert_eq!(config.start_size(Some(SMALL_CAP_MS / 2 + 1)), Size::Medium);
    assert_eq!(config.start_size(Some(u64::MAX)), Size::Big);
}

#[test]
fn the_size_rule_preserves_saturation_when_both_run_and_cap_exceed_milliseconds() {
    let seconds = u64::MAX / 1_000 + 1;
    let config = HostConfig::parse(&format!(
        "{CFG}\n[tla]\nhistory_factor = 2\n[sizes.small]\ntime_cap = '{seconds}s'\n"
    ))
    .unwrap();
    assert_eq!(config.start_size(Some(u64::MAX)), Size::Small);
}

#[test]
fn a_size_has_a_disk_cap_only_when_the_host_sets_one() {
    let config = HostConfig::parse(CFG).unwrap();
    assert_eq!(config.size(Size::Small).disk_cap_mib, None);
    let config = HostConfig::parse(&format!(
        "{CFG}\n[sizes.small]\ndisk_cap = \"20GiB\"\n[sizes.big]\ndisk_cap = \"150GiB\"\n"
    ))
    .unwrap();
    assert_eq!(config.size(Size::Small).disk_cap_mib, Some(20 * 1024));
    assert_eq!(config.size(Size::Medium).disk_cap_mib, None);
    assert_eq!(config.size(Size::Big).disk_cap_mib, Some(150 * 1024));
    let example = HostConfig::parse(example_toml()).unwrap();
    let caps = [Size::Small, Size::Medium, Size::Big].map(|size| example.size(size).disk_cap_mib);
    assert_eq!(caps, [20, 60, 150].map(|gib| Some(gib * 1024)));
}

#[test]
fn a_zero_or_malformed_disk_cap_is_refused() {
    assert!(matches!(
        refused(&format!("{CFG}\n[sizes.medium]\ndisk_cap = \"0GiB\"\n")),
        ConfigError::ZeroSize {
            size: "medium",
            field: "disk_cap"
        }
    ));
    assert!(matches!(
        refused(&format!("{CFG}\n[sizes.medium]\ndisk_cap = \"lots\"\n")),
        ConfigError::Unit { .. }
    ));
}
