use crate::{ForgeConfig, HostConfig};

const BASE_HOST: &str = "\
[cpus]
general = [0, 1, 2, 3]
tla = [4, 5, 6, 7]
[memory]
total = '16GiB'
reserve = '2GiB'
";

const GITEA_FULL: &str = "\n\
[forges.gt]
kind = 'gitea'
api_url = 'https://gitea.example.invalid/api/v1/'
token_file = '/run/secrets/wrq-gitea-token'
job_label = 'wrq-ci'
image = 'gitea/act_runner:latest'
job_image = 'wrq-job:current'
network = 'ci'
extra_hosts = ['gitea.example.invalid:10.0.0.2']
ca_file = '/etc/ssl/gitea-ca.crt'
valid_volumes = ['cargo-registry']
cpu_values = [2, 4]
memory_values_gib = [4, 8]
default_cpus = 2
default_memory_gib = 4
ci_cap = '30m'
grace = '1m'
freeze_cap = '80s'
poll_interval = '7s'
";

#[test]
fn gitea_config_parses_projects_to_forgejo_and_roundtrips_ledger() {
    let config = HostConfig::parse(&format!("{BASE_HOST}{GITEA_FULL}")).unwrap();
    assert_eq!(config.gitea_forges().count(), 1);

    let gt = config.forges["gt"].as_gitea().unwrap();
    assert_eq!(gt.api_url, "https://gitea.example.invalid/api/v1");
    assert!(gt.reuse_registration);
    assert_eq!(gt.job_image, "wrq-job:current");
    assert_eq!(gt.freeze_cap_secs.get(), 80);
    assert_eq!(gt.poll_interval_secs, 7);
    assert!(config.forges["gt"].as_forgejo().is_none());
    assert!(config.forges["gt"].as_github().is_none());
    assert!(config.forges["gt"].as_gitlab().is_none());
    assert_eq!(
        config.forges["gt"].image_names().collect::<Vec<_>>(),
        vec!["gitea/act_runner:latest", "wrq-job:current"]
    );
    assert_eq!(config.forges["gt"].freeze_cap_secs().get(), 80);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("gt")), 80);

    let projected = gt.to_forgejo_config("/run/engine.sock".into());
    assert_eq!(projected.api_url, gt.api_url);
    assert_eq!(projected.job_label.as_deref(), Some("wrq-ci"));
    assert_eq!(projected.docker_socket, "/run/engine.sock");

    // Ledger JSON snapshot round-trips Gitea forges via saved_gitea_forges.
    let ledger = crate::Ledger::new(config.clone());
    let saved = serde_json::to_value(&ledger).unwrap();
    let forge = &saved["config"]["saved_gitea_forges"]["gt"]["gitea"];
    assert_eq!(forge["poll_interval_secs"], 7);
    assert_eq!(forge["ci_cap_secs"], 1800);
    assert_eq!(forge["grace_secs"], 60);
    assert_eq!(forge["freeze_cap_secs"], 80);
    let restored: crate::Ledger = serde_json::from_value(saved).unwrap();
    assert!(matches!(
        restored.config().forges.get("gt"),
        Some(ForgeConfig::Gitea(_))
    ));
    assert_eq!(restored.config().forges["gt"], config.forges["gt"]);
}

#[test]
fn gitea_config_rejects_invalid_fields() {
    let parse_err = |tail: &str| {
        HostConfig::parse(&format!("{BASE_HOST}{tail}"))
            .unwrap_err()
            .to_string()
    };
    for (tail, expected) in [
        (
            "\n[forges.g]\nkind='gitea'\nreuse_registration='false'\n",
            "`reuse_registration` has an invalid type or value",
        ),
        (
            "\n[forges.g]\nkind='gitea'\nci_cap='0s'\n",
            "`ci_cap` must be above zero",
        ),
        (
            "\n[forges.g]\nkind='gitea'\nci_cap='bad'\n",
            "`ci_cap` must be a duration",
        ),
        (
            "\n[forges.g]\nkind='gitea'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\n",
            "`api_url` is required",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\n",
            "`api_url` must be an HTTP(S) URL ending in `/api/v1`",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='rel/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\n",
            "`token_file` must be an absolute file path",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\njob_label='wrq'\nimage='i'\njob_image='j'\n",
            "`token_file` is required",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='/tok'\njob_label='bad label'\nimage='i'\njob_image='j'\n",
            "`job_label` must be one nonempty word",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\nvalid_volumes=['a b']\n",
            "`valid_volumes` values must be nonempty words",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\nca_file='rel.crt'\n",
            "`ca_file` must be an absolute file path",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\npoll_interval='0s'\n",
            "`poll_interval` must be above zero",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url='https://gitea.example/api/v1'\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\nextra_key=1\n",
            "`extra_key` is not valid for this kind",
        ),
        (
            "\n[forges.g]\nkind='gitea'\napi_url=123\ntoken_file='/tok'\njob_label='wrq'\nimage='i'\njob_image='j'\n",
            "`api_url` has an invalid type or value",
        ),
    ] {
        let msg = parse_err(tail);
        assert!(msg.contains(expected), "expected {expected:?} in {msg:?}");
    }
}
