use crate::{ForgeConfig, GitlabScope, HostConfig};

const BASE_HOST: &str = "\
[cpus]
general = [0, 1, 2, 3]
tla = [4, 5, 6, 7]
[memory]
total = '16GiB'
reserve = '2GiB'
";

const GITLAB_PROJECTS: &str = "\n\
[forges.gl]
kind = 'gitlab'
projects = ['group/sub/project']
token_file = '/run/secrets/gitlab-token'
job_label = 'wrq-ci'
image = 'registry.gitlab.com/gitlab-org/gitlab-runner:latest'
";

const GITLAB_GROUP: &str = "\n\
[forges.corp]
kind = 'gitlab'
api_url = 'https://gitlab.example.invalid/api/v4/'
group = 'org/team'
token_file = '/run/secrets/corp-gitlab'
job_label = 'wrq-ci'
image = 'registry.gitlab.com/gitlab-org/gitlab-runner:v17'
default_job_image = 'rust:1.99'
network = 'ci'
extra_hosts = ['gitlab.example.invalid:10.0.0.2']
ca_file = '/etc/ssl/corp-ca.crt'
valid_volumes = ['cargo-registry']
cpu_values = [2, 4]
memory_values_gib = [4, 8]
default_cpus = 2
default_memory_gib = 4
ci_cap = '30m'
grace = '1m'
freeze_cap = '90s'
poll_interval = '10s'
accept_actors = ['alice']
accept_branches = ['main', 'features/*']
accept_events = ['push', 'merge_request_event']
";

#[test]
fn gitlab_config_parses_projects_and_group_and_roundtrips_ledger() {
    let config = HostConfig::parse(&format!("{BASE_HOST}{GITLAB_PROJECTS}{GITLAB_GROUP}")).unwrap();
    assert_eq!(config.gitlab_forges().count(), 2);

    let gl = config.forges["gl"].as_gitlab().unwrap();
    assert_eq!(gl.api_url, "https://gitlab.com/api/v4");
    assert_eq!(gl.default_job_image, "alpine:latest");
    assert_eq!(gl.poll_interval_secs, 5);
    assert_eq!(
        gl.scope,
        GitlabScope::Projects(vec!["group/sub/project".into()])
    );
    assert!(config.forges["gl"].as_forgejo().is_none());
    assert!(config.forges["gl"].as_github().is_none());
    assert_eq!(
        config.forges["gl"].image_names().collect::<Vec<_>>(),
        vec![
            "registry.gitlab.com/gitlab-org/gitlab-runner:latest",
            "alpine:latest"
        ]
    );

    let corp = config.forges["corp"].as_gitlab().unwrap();
    assert_eq!(corp.api_url, "https://gitlab.example.invalid/api/v4");
    assert_eq!(corp.scope, GitlabScope::Group("org/team".into()));
    assert_eq!(corp.default_job_image, "rust:1.99");
    assert_eq!(corp.freeze_cap_secs.get(), 90);
    assert_eq!(corp.poll_interval_secs, 10);
    assert_eq!(corp.accept_actors, vec!["alice"]);
    assert_eq!(corp.accept_branches, vec!["main", "features/*"]);
    assert_eq!(corp.accept_events, vec!["push", "merge_request_event"]);
    assert!(crate::matches_glob("*", "anything"));
    assert!(crate::matches_glob("*", "*a"));
    assert!(crate::matches_glob("*a", "*ba"));
    assert!(crate::matches_glob("**", "foo"));
    assert!(crate::matches_glob("", ""));
    assert!(!crate::matches_glob("", "a"));
    assert!(crate::matches_glob("features/*", "features/870-fix"));
    assert!(crate::matches_glob("a*b*c", "axxxbyyyc"));
    assert!(crate::matches_glob("main*", "main"));
    assert!(!crate::matches_glob("features/*", "main"));
    assert!(!crate::matches_glob("a*b", "axxxc"));
    assert_eq!(config.forges["corp"].freeze_cap_secs().get(), 90);
    assert_eq!(config.ci_freeze_cap_secs_for(Some("corp")), 90);

    // Ledger JSON snapshot round-trips GitLab forges via saved_gitlab_forges.
    let ledger = crate::Ledger::new(config.clone());
    let saved = serde_json::to_value(&ledger).unwrap();
    let forge = &saved["config"]["saved_gitlab_forges"]["corp"]["gitlab"];
    assert_eq!(forge["poll_interval_secs"], 10);
    assert_eq!(forge["ci_cap_secs"], 1800);
    assert_eq!(forge["grace_secs"], 60);
    assert_eq!(forge["freeze_cap_secs"], 90);
    let restored: crate::Ledger = serde_json::from_value(saved).unwrap();
    assert!(matches!(
        restored.config().forges.get("gl"),
        Some(ForgeConfig::Gitlab(_))
    ));
    assert_eq!(restored.config().forges["corp"], config.forges["corp"]);
}

#[test]
fn gitlab_config_rejects_invalid_fields() {
    let parse_err = |tail: &str| {
        HostConfig::parse(&format!("{BASE_HOST}{tail}"))
            .unwrap_err()
            .to_string()
    };
    for (tail, expected) in [
        (
            "\n[forges.g]\nkind='gitlab'\nci_cap='0s'\n",
            "`ci_cap` must be above zero",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nci_cap='nope'\n",
            "`ci_cap` must be a duration",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='rel/token'\njob_label='wrq'\nimage='img'\n",
            "`token_file` must be an absolute file path",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\njob_label='wrq'\nimage='img'\n",
            "`token_file` is required",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['bad']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\n",
            "`projects` must be a nonempty list",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\ngroup='..'\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\n",
            "`group` must be a GitLab group path",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ngroup='a'\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\n",
            "set exactly one of `projects` and `group`",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='bad label'\nimage='img'\n",
            "`job_label` must be one nonempty word",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\nvalid_volumes=['a b']\n",
            "`valid_volumes` values must be nonempty words",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\napi_url='ftp://bad'\n",
            "`api_url` must be an HTTP(S) URL",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\nca_file='rel.crt'\n",
            "`ca_file` must be an absolute file path",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\npoll_interval='0s'\n",
            "`poll_interval` must be above zero",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=['a/b']\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\nextra_key=1\n",
            "`extra_key` is not valid for this kind",
        ),
        (
            "\n[forges.g]\nkind='gitlab'\nprojects=123\ntoken_file='/tok'\njob_label='wrq'\nimage='img'\n",
            "`projects` has an invalid type or value",
        ),
    ] {
        let msg = parse_err(tail);
        assert!(msg.contains(expected), "expected {expected:?} in {msg:?}");
    }
}
