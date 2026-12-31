//! Validated Gitea Actions forge settings for `[forges.<name>]` with `kind = "gitea"`.
//!
//! Parses and validates Gitea API URL, admin token file path, runner label, sizing profiles,
//! runner/job images, and network/CA options without reading any credential file from disk.

use super::{
    default_ci_cap_secs, default_ci_cpu, default_ci_cpus, default_ci_freeze_cap_secs,
    default_ci_memory, default_ci_memory_gib, default_grace_secs, ConfigError, ForgejoConfig,
    ForgejoScope,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

/// A named Gitea forge's validated settings. Loading never reads a credential file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GiteaConfig {
    /// Gitea REST API v1 base URL, without a trailing slash (e.g. `https://gitea.example.com/api/v1`).
    pub api_url: String,
    /// Absolute path to a Gitea site-admin API token file.
    pub token_file: PathBuf,
    /// The required `runs-on` label.
    pub job_label: String,
    /// CPU counts offered by sizing labels (`cpu-N`).
    pub cpu_values: Vec<NonZeroU32>,
    /// Memory counts offered by sizing labels (`mem-N`), in GiB.
    pub memory_values_gib: Vec<NonZeroU32>,
    /// CPU count when no sizing label specifies it.
    pub default_cpus: NonZeroU32,
    /// Memory in GiB when no sizing label specifies it.
    pub default_memory_gib: NonZeroU32,
    /// Image containing `gitea-runner` / `act_runner`.
    pub image: String,
    /// Job container image announced for each label (`<label>:docker://<job_image>`).
    pub job_image: String,
    /// An additional container network for the runner.
    pub network: Option<String>,
    /// Extra host mappings for connecting to the forge.
    pub extra_hosts: Vec<String>,
    /// Path to a private CA certificate.
    pub ca_file: Option<String>,
    /// Allowed named volumes.
    pub valid_volumes: Vec<String>,
    /// Maximum job run time in seconds.
    #[serde(rename = "ci_cap", with = "crate::duration_text::seconds")]
    pub ci_cap_secs: u64,
    /// Extra seconds allowed for the runner to finish after the CI cap.
    #[serde(rename = "grace", with = "crate::duration_text::seconds")]
    pub grace_secs: u64,
    /// Cumulative load-freeze cap in seconds per attempt.
    #[serde(rename = "freeze_cap", with = "crate::duration_text::nonzero_seconds")]
    pub freeze_cap_secs: NonZeroU32,
    /// Reuse a runner registration across one-job containers (default on in host.toml).
    /// Saved requests predating this field used ephemeral registrations.
    #[serde(default)]
    pub reuse_registration: bool,
    /// Seconds between Gitea Actions polls (default 5).
    #[serde(
        default = "default_gitea_poll_interval_secs",
        rename = "poll_interval",
        with = "crate::duration_text::seconds"
    )]
    pub poll_interval_secs: u64,
}

const fn default_gitea_poll_interval_secs() -> u64 {
    5
}

impl GiteaConfig {
    /// Project these settings into the shared `ForgejoConfig` shape used by `gitea_launch`.
    #[must_use]
    pub fn to_forgejo_config(&self, docker_socket: String) -> ForgejoConfig {
        ForgejoConfig {
            api_url: self.api_url.clone(),
            scope: ForgejoScope::Instance,
            repositories: Vec::new(),
            token_file: self.token_file.to_string_lossy().into_owned(),
            registration_file: String::new(),
            registration_secret: None,
            config_dir: String::new(),
            freeze_ready: Vec::new(),
            priority: 50,
            job_image: self.job_image.clone(),
            job_label: Some(self.job_label.clone()),
            poll_interval_secs: self.poll_interval_secs,
            cpu_values: self.cpu_values.iter().map(|n| n.get()).collect(),
            memory_values_gib: self.memory_values_gib.iter().map(|n| n.get()).collect(),
            default_cpus: self.default_cpus.get(),
            default_memory_gib: self.default_memory_gib.get(),
            ci_cap_secs: self.ci_cap_secs,
            grace_secs: self.grace_secs,
            freeze_cap_secs: self.freeze_cap_secs,
            image: self.image.clone(),
            docker_socket,
            network: self.network.clone(),
            extra_hosts: self.extra_hosts.clone(),
            ca_file: self.ca_file.clone(),
            valid_volumes: self.valid_volumes.clone(),
        }
    }
}

struct GiteaTable<'a> {
    name: &'a str,
    table: toml::Table,
}

impl GiteaTable<'_> {
    fn error(&self, key: &str, problem: &str) -> ConfigError {
        ConfigError::InvalidForge {
            name: self.name.to_owned(),
            reason: format!("kind `gitea`: `{key}` {problem}"),
        }
    }

    fn take<T: DeserializeOwned>(&mut self, key: &str) -> Result<Option<T>, ConfigError> {
        self.table
            .remove(key)
            .map(|value| {
                // Deserialization errors can contain the supplied value, so never forward them.
                value
                    .try_into()
                    .map_err(|_redacted| self.error(key, "has an invalid type or value"))
            })
            .transpose()
    }

    fn word(&mut self, key: &str) -> Result<Option<String>, ConfigError> {
        let word = self.take::<String>(key)?;
        if word.as_deref().is_some_and(|word| !one_word(word)) {
            return Err(self.error(key, "must be one nonempty word"));
        }
        Ok(word)
    }

    fn words(&mut self, key: &str) -> Result<Vec<String>, ConfigError> {
        let words: Vec<String> = self.take(key)?.unwrap_or_default();
        if words.iter().any(|word| !one_word(word)) {
            return Err(self.error(key, "values must be nonempty words"));
        }
        Ok(words)
    }

    fn seconds(&mut self, key: &str, default: u64) -> Result<u64, ConfigError> {
        let Some(text) = self.take::<String>(key)? else {
            return Ok(default);
        };
        crate::parse_duration_secs(&text).map_err(|_redacted| self.error(key, "must be a duration"))
    }

    fn token_file(&mut self) -> Result<PathBuf, ConfigError> {
        match self.take::<PathBuf>("token_file")? {
            Some(path) if absolute_file(&path) => Ok(path),
            Some(_) => Err(self.error("token_file", "must be an absolute file path")),
            None => Err(self.error("token_file", "is required")),
        }
    }

    fn api_url(&mut self) -> Result<String, ConfigError> {
        let Some(text) = self.take::<String>("api_url")? else {
            return Err(self.error("api_url", "is required"));
        };
        let error = || {
            self.error(
                "api_url",
                "must be an HTTP(S) URL ending in `/api/v1` without credentials, query or fragment",
            )
        };
        let url = url::Url::parse(&text).map_err(|_redacted| error())?;
        let trimmed = url.as_str().trim_end_matches('/');
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !trimmed.ends_with("/api/v1")
        {
            return Err(error());
        }
        Ok(trimmed.to_owned())
    }
}

fn absolute_file(path: &Path) -> bool {
    path.is_absolute() && path.file_name().is_some()
}

fn one_word(word: &str) -> bool {
    !word.is_empty() && !word.contains(char::is_whitespace)
}

pub(super) fn parse(name: &str, table: toml::Table) -> Result<GiteaConfig, ConfigError> {
    let mut raw = GiteaTable { name, table };
    let ci_cap_secs = raw.seconds("ci_cap", default_ci_cap_secs())?;
    if ci_cap_secs == 0 {
        return Err(raw.error("ci_cap", "must be above zero"));
    }
    let api_url = raw.api_url();
    let token_file = raw.token_file();
    let job_label = raw.word("job_label")?;
    let image = raw.word("image")?;
    let job_image = raw.word("job_image")?;
    let cpu_values = raw
        .take("cpu_values")?
        .unwrap_or_else(|| positive_defaults(default_ci_cpus()));
    let memory_values_gib = raw
        .take("memory_values_gib")?
        .unwrap_or_else(|| positive_defaults(default_ci_memory()));
    let default_cpus = raw
        .take("default_cpus")?
        .unwrap_or_else(|| nonzero_default(default_ci_cpu()));
    let default_memory_gib = raw
        .take("default_memory_gib")?
        .unwrap_or_else(|| nonzero_default(default_ci_memory_gib()));
    let network = raw.word("network")?;
    let extra_hosts = raw.words("extra_hosts")?;
    let ca_file = raw.word("ca_file")?;
    if ca_file
        .as_deref()
        .is_some_and(|path| !absolute_file(Path::new(path)))
    {
        return Err(raw.error("ca_file", "must be an absolute file path"));
    }
    let valid_volumes = raw.words("valid_volumes")?;
    let grace_secs = raw.seconds("grace", default_grace_secs())?;
    let freeze_cap_secs = raw
        .take::<crate::duration_text::nonzero_seconds::Text>("freeze_cap")?
        .map(|value| value.0)
        .unwrap_or_else(default_ci_freeze_cap_secs);
    let reuse_registration = raw.take("reuse_registration")?.unwrap_or(true);
    let poll_interval_secs = raw
        .take::<crate::duration_text::seconds::Text>("poll_interval")?
        .map(|value| value.0)
        .unwrap_or_else(default_gitea_poll_interval_secs);
    if poll_interval_secs == 0 {
        return Err(raw.error("poll_interval", "must be above zero"));
    }
    if let Some(key) = raw.table.keys().next() {
        return Err(raw.error(key, "is not valid for this kind"));
    }
    Ok(GiteaConfig {
        api_url: api_url?,
        token_file: token_file?,
        job_label: job_label.ok_or_else(|| raw.error("job_label", "is required"))?,
        cpu_values,
        memory_values_gib,
        default_cpus,
        default_memory_gib,
        image: image.ok_or_else(|| raw.error("image", "is required"))?,
        job_image: job_image.ok_or_else(|| raw.error("job_image", "is required"))?,
        network,
        extra_hosts,
        ca_file,
        valid_volumes,
        ci_cap_secs,
        grace_secs,
        freeze_cap_secs,
        reuse_registration,
        poll_interval_secs,
    })
}

fn nonzero_default(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("CI defaults are positive")
}

fn positive_defaults(values: Vec<u32>) -> Vec<NonZeroU32> {
    values.into_iter().map(nonzero_default).collect()
}
