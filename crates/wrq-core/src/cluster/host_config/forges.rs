//! Named forge configuration and Forgejo operator input.
//! Validates forge-specific settings and restores older forge snapshots.

use super::{
    gitea_config, github_config, gitlab_config, unit, ConfigError, GiteaConfig, GithubConfig,
    GitlabConfig,
};
use crate::units::parse_duration_secs;
use serde::{Deserialize, Serialize};

/// The settings selected by a named forge's `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeConfig {
    /// GitHub settings.
    Github(GithubConfig),
    /// GitLab settings.
    Gitlab(GitlabConfig),
    /// Gitea settings.
    Gitea(GiteaConfig),
    /// Forgejo settings. Keep the untagged snapshot shape from before GitHub support.
    #[serde(untagged)]
    Forgejo(ForgejoConfig),
}

impl ForgeConfig {
    /// Return these settings only if they belong to Forgejo.
    pub fn as_forgejo(&self) -> Option<&ForgejoConfig> {
        match self {
            Self::Forgejo(config) => Some(config),
            Self::Github(_) | Self::Gitlab(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to GitHub.
    pub fn as_github(&self) -> Option<&GithubConfig> {
        match self {
            Self::Github(config) => Some(config),
            Self::Forgejo(_) | Self::Gitlab(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to GitLab.
    pub fn as_gitlab(&self) -> Option<&GitlabConfig> {
        match self {
            Self::Gitlab(config) => Some(config),
            Self::Forgejo(_) | Self::Github(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to Gitea.
    pub fn as_gitea(&self) -> Option<&GiteaConfig> {
        match self {
            Self::Gitea(config) => Some(config),
            Self::Forgejo(_) | Self::Github(_) | Self::Gitlab(_) => None,
        }
    }

    /// Cumulative load-freeze cap in seconds for this forge.
    pub fn freeze_cap_secs(&self) -> std::num::NonZeroU32 {
        match self {
            Self::Forgejo(config) => config.freeze_cap_secs,
            Self::Github(config) => config.freeze_cap_secs,
            Self::Gitlab(config) => config.freeze_cap_secs,
            Self::Gitea(config) => config.freeze_cap_secs,
        }
    }

    /// Images named by this configuration, protected from image maintenance.
    pub fn image_names(&self) -> impl Iterator<Item = &str> {
        match self {
            Self::Github(config) => [Some(config.image.as_str()), config.kvm_image.as_deref()],
            Self::Gitlab(config) => [
                Some(config.image.as_str()),
                Some(config.default_job_image.as_str()),
            ],
            Self::Gitea(config) => [Some(config.image.as_str()), Some(config.job_image.as_str())],
            Self::Forgejo(config) => [Some(config.image.as_str()), Some(config.job_image.as_str())],
        }
        .into_iter()
        .flatten()
    }
}

/// Which waiting CI jobs the Forgejo poll asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgejoScope {
    /// The listed repositories, one request each. The runner is registered for them, and the poll
    /// token is their owner's.
    #[default]
    Repositories,
    /// Every repository of the instance, in one request to the admin route. The runner is an
    /// instance runner, and the poll token a site administrator's with the `read:admin` scope.
    Instance,
}

/// Settings for polling Forgejo for waiting CI jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoConfig {
    /// CPU counts offered to Forgejo jobs.
    #[serde(default = "default_ci_cpus")]
    pub cpu_values: Vec<u32>,
    /// Memory counts offered to Forgejo jobs, in GiB.
    #[serde(default = "default_ci_memory")]
    pub memory_values_gib: Vec<u32>,
    /// Default CPU count when the job omits a CPU label.
    #[serde(default = "default_ci_cpu")]
    pub default_cpus: u32,
    /// Default memory in GiB when the job omits a memory label.
    #[serde(default = "default_ci_memory_gib")]
    pub default_memory_gib: u32,
    /// The Forgejo API address the poll asks, such as `https://git.example.test/api/v1`.
    #[serde(default)]
    pub api_url: String,
    /// Which jobs the poll asks for; `scope = "repositories"` when the key is omitted.
    #[serde(default)]
    pub scope: ForgejoScope,
    /// Forgejo repositories to poll, in `owner/name` form: required for the `repositories` scope,
    /// refused for the `instance` scope, where it is empty.
    #[serde(default)]
    pub repositories: Vec<String>,
    /// Legacy workflow job names, parsed for fallback compatibility but not used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freeze_ready: Vec<String>,
    /// Cumulative load-freeze seconds per CI attempt; defaults to 120.
    #[serde(default = "default_ci_freeze_cap_secs")]
    #[serde(rename = "freeze_cap", with = "crate::duration_text::nonzero_seconds")]
    pub freeze_cap_secs: std::num::NonZeroU32,
    /// Poll interval in seconds; defaults to two seconds when omitted from TOML.
    #[serde(rename = "poll_interval", with = "crate::duration_text::seconds")]
    pub poll_interval_secs: u64,
    /// Path to the read-only API token file. Its permissions must be `0600`.
    pub token_file: String,
    /// The priority of every CI job; the default is above container and TLA jobs.
    #[serde(default = "default_ci_priority")]
    pub priority: i32,
    /// The longest a CI task may run, in seconds; it becomes the runner's `runner.timeout`.
    #[serde(default = "default_ci_cap_secs")]
    #[serde(rename = "ci_cap", with = "crate::duration_text::seconds")]
    pub ci_cap_secs: u64,
    /// Seconds a one-job container job may run past the CI cap before wrq stops it.
    #[serde(default = "default_grace_secs")]
    #[serde(rename = "grace", with = "crate::duration_text::seconds")]
    pub grace_secs: u64,
    /// The `forgejo-runner` image that runs a one-job.
    #[serde(default = "default_image")]
    pub image: String,
    /// Host-local registration path when no `registration_secret` is configured. Mode `0600`.
    #[serde(default = "default_registration_file")]
    pub registration_file: String,
    /// Optional registration name in the runner's own secret store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_secret: Option<String>,
    /// The directory, in the filesystem of the process that runs wrq, where each one-job's
    /// generated config is written (mode `0600`) before it is copied into the container.
    #[serde(default = "default_config_dir")]
    pub config_dir: String,
    /// The Docker daemon's socket as the daemon's host names it. It is mounted into each one-job
    /// so the runner can create the workflow's containers; it is the path wrq itself was given
    /// the socket from.
    #[serde(default = "default_docker_socket")]
    pub docker_socket: String,
    /// A label a job's `runs-on` must carry for wrq to take the job; with none set, wrq takes every
    /// waiting job of the polled repositories. It lets wrq run beside another runner, taking only
    /// the jobs that ask for it.
    #[serde(default)]
    pub job_label: Option<String>,
    /// The image a task's job container runs in, for a registration in the connections format
    /// (`server.connections`), which carries no labels: wrq announces `job_label` and the sizing
    /// labels from this table as `<label>:docker://<job_image>`.
    #[serde(default = "default_job_image")]
    pub job_image: String,
    /// A Docker network each one-job joins besides its own, such as `forgejo`, where the proxy of
    /// an instance with a private name answers to it.
    #[serde(default)]
    pub network: Option<String>,
    /// `host:ip` entries (`git.example.test:host-gateway`) written as `extra_hosts` of the one-job and
    /// as `--add-host` options of the containers its runner creates.
    #[serde(default)]
    pub extra_hosts: Vec<String>,
    /// The CA that signed the instance's certificate, a path on the Docker host: mounted read-only
    /// into the one-job and into every container its runner creates, with the environment that
    /// makes the runner, Node and git trust it.
    #[serde(default)]
    pub ca_file: Option<String>,
    /// Host paths and named volumes workflows may mount; shared across all repositories.
    #[serde(default)]
    pub valid_volumes: Vec<String>,
}

impl ForgejoConfig {
    /// Conventional Docker socket path shared by hosts that use the default setup.
    pub const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

    /// Whether a registration reference can name a single file in the runner's secret store.
    pub fn valid_registration_secret(name: &str) -> bool {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawForgejoConfig {
    #[serde(default = "default_ci_cpus")]
    cpu_values: Vec<u32>,
    #[serde(default = "default_ci_memory")]
    memory_values_gib: Vec<u32>,
    #[serde(default = "default_ci_cpu")]
    default_cpus: u32,
    #[serde(default = "default_ci_memory_gib")]
    default_memory_gib: u32,
    api_url: String,
    #[serde(default)]
    scope: ForgejoScope,
    repositories: Option<Vec<String>>,
    #[serde(default)]
    freeze_ready: Vec<String>,
    #[serde(default = "default_ci_freeze_cap_secs")]
    #[serde(rename = "freeze_cap", with = "crate::duration_text::nonzero_seconds")]
    freeze_cap_secs: std::num::NonZeroU32,
    #[serde(default = "default_forgejo_interval")]
    #[serde(rename = "poll_interval", with = "crate::duration_text::seconds")]
    poll_interval_secs: u64,
    token_file: String,
    priority: Option<i32>,
    ci_cap: Option<String>,
    grace: Option<String>,
    image: Option<String>,
    registration_file: Option<String>,
    registration_secret: Option<String>,
    config_dir: Option<String>,
    docker_socket: Option<String>,
    job_label: Option<String>,
    job_image: Option<String>,
    network: Option<String>,
    #[serde(default)]
    extra_hosts: Vec<String>,
    ca_file: Option<String>,
    #[serde(default)]
    valid_volumes: Vec<String>,
}

pub(super) fn default_ci_cpus() -> Vec<u32> {
    vec![1, 2, 4, 8, 16]
}
pub(super) fn default_ci_memory() -> Vec<u32> {
    vec![2, 4, 8, 16, 32]
}
pub(super) const fn default_ci_cpu() -> u32 {
    4
}
pub(super) const fn default_ci_memory_gib() -> u32 {
    8
}

const fn default_forgejo_interval() -> u64 {
    2
}

/// Above a container job's default (100) and a TLA job's (50).
const fn default_ci_priority() -> i32 {
    200
}

pub(super) const fn default_ci_freeze_cap_secs() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(120).expect("nonzero CI freeze cap")
}

/// The Forgejo runner's own default `runner.timeout`, 3 hours.
pub(super) const fn default_ci_cap_secs() -> u64 {
    3 * 3600
}

pub(super) const fn default_grace_secs() -> u64 {
    120
}

fn default_image() -> String {
    "code.forgejo.org/forgejo/runner:13.2.0".to_owned()
}

fn default_job_image() -> String {
    "docker.io/library/node:lts-trixie".to_owned()
}

fn default_registration_file() -> String {
    "/etc/wrq/forgejo/registration".to_owned()
}

fn default_config_dir() -> String {
    "/var/lib/wrq/forgejo".to_owned()
}

fn default_docker_socket() -> String {
    ForgejoConfig::DEFAULT_DOCKER_SOCKET.to_owned()
}

/// Read the previous ledger shape without accepting it as host TOML.
pub(super) fn read_forges_snapshot<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<String, ForgeConfig>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Snapshot {
        Named(std::collections::BTreeMap<String, ForgeConfig>),
        Single(Box<ForgejoConfig>),
    }
    Ok(match Option::<Snapshot>::deserialize(deserializer)? {
        Some(Snapshot::Named(forges)) => forges,
        Some(Snapshot::Single(forgejo)) => {
            [("forgejo".into(), ForgeConfig::Forgejo(*forgejo))].into()
        }
        None => std::collections::BTreeMap::new(),
    })
}

pub(super) fn parse_forge(name: &str, mut table: toml::Table) -> Result<ForgeConfig, ConfigError> {
    let invalid = |reason: String| ConfigError::InvalidForge {
        name: name.to_owned(),
        reason,
    };
    match table.remove("kind").as_ref().and_then(toml::Value::as_str) {
        Some("forgejo") => {
            let raw = toml::Value::Table(table)
                .try_into()
                .map_err(|error: toml::de::Error| {
                    invalid(format!("kind `forgejo`: {}", error.message()))
                })?;
            forgejo_config(name, raw).map(ForgeConfig::Forgejo)
        }
        Some("github") => github_config::parse(name, table).map(ForgeConfig::Github),
        Some("gitlab") => gitlab_config::parse(name, table).map(ForgeConfig::Gitlab),
        Some("gitea") => gitea_config::parse(name, table).map(ForgeConfig::Gitea),
        Some(kind) => Err(invalid(format!("unknown kind `{kind}`"))),
        None => Err(invalid("`kind` must name a forge kind".to_owned())),
    }
}

/// A Forgejo table, its optional fields defaulted and checked.
fn forgejo_config(name: &str, raw: RawForgejoConfig) -> Result<ForgejoConfig, ConfigError> {
    let invalid = |key: &str, problem: &str| ConfigError::InvalidForge {
        name: name.to_owned(),
        reason: format!("`{key}` {problem}"),
    };
    for (key, has_zero) in [
        ("cpu_values", raw.cpu_values.contains(&0)),
        ("memory_values_gib", raw.memory_values_gib.contains(&0)),
        ("default_cpus", raw.default_cpus == 0),
        ("default_memory_gib", raw.default_memory_gib == 0),
        ("poll_interval", raw.poll_interval_secs == 0),
    ] {
        if has_zero {
            return Err(invalid(key, "must be above zero"));
        }
    }
    for (key, words) in [
        ("network", raw.network.as_slice()),
        ("extra_hosts", raw.extra_hosts.as_slice()),
        ("ca_file", raw.ca_file.as_slice()),
    ] {
        if words
            .iter()
            .any(|word| word.is_empty() || word.contains(char::is_whitespace))
        {
            return Err(invalid(key, "values must be one word each"));
        }
    }
    if raw
        .registration_secret
        .as_deref()
        .is_some_and(|name| !ForgejoConfig::valid_registration_secret(name))
    {
        return Err(invalid(
            "registration_secret",
            "must be a name of ASCII letters, digits, hyphens or underscores",
        ));
    }
    let repositories = match (raw.scope, raw.repositories) {
        (ForgejoScope::Repositories, Some(list)) => list,
        (ForgejoScope::Repositories, None) => {
            return Err(invalid(
                "repositories",
                "is required when `scope` is \"repositories\" (the default)",
            ));
        }
        (ForgejoScope::Instance, None) => Vec::new(),
        (ForgejoScope::Instance, Some(_)) => {
            return Err(invalid(
                "repositories",
                "is not allowed when `scope` is \"instance\"",
            ));
        }
    };
    let seconds = |key: &str, text: Option<String>, default: u64| {
        text.map_or(Ok(default), |text| {
            unit(&format!("forges.{name}.{key}"), parse_duration_secs(&text))
        })
    };
    let ci_cap_secs = seconds("ci_cap", raw.ci_cap, default_ci_cap_secs())?;
    if ci_cap_secs == 0 {
        return Err(invalid("ci_cap", "must be above zero"));
    }
    Ok(ForgejoConfig {
        cpu_values: raw.cpu_values,
        memory_values_gib: raw.memory_values_gib,
        default_cpus: raw.default_cpus,
        default_memory_gib: raw.default_memory_gib,
        api_url: raw.api_url.trim_end_matches('/').to_owned(),
        scope: raw.scope,
        repositories,
        freeze_ready: raw.freeze_ready,
        freeze_cap_secs: raw.freeze_cap_secs,
        poll_interval_secs: raw.poll_interval_secs,
        token_file: raw.token_file,
        priority: raw.priority.unwrap_or_else(default_ci_priority),
        ci_cap_secs,
        grace_secs: seconds("grace", raw.grace, default_grace_secs())?,
        image: raw.image.unwrap_or_else(default_image),
        registration_file: raw
            .registration_file
            .unwrap_or_else(default_registration_file),
        registration_secret: raw.registration_secret,
        config_dir: raw.config_dir.unwrap_or_else(default_config_dir),
        docker_socket: raw.docker_socket.unwrap_or_else(default_docker_socket),
        job_label: raw.job_label,
        job_image: raw.job_image.unwrap_or_else(default_job_image),
        network: raw.network,
        extra_hosts: raw.extra_hosts,
        ca_file: raw.ca_file,
        valid_volumes: raw.valid_volumes,
    })
}
