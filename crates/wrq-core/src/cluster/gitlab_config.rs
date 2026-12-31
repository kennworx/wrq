//! Validated GitLab CI forge settings for `[forges.<name>]` with `kind = "gitlab"`.
//!
//! Parses and validates GitLab API URL, token file path, project/group scope, sizing labels,
//! runner image, and admission filters without reading any credential file from disk.

use super::{
    default_ci_cap_secs, default_ci_cpu, default_ci_cpus, default_ci_freeze_cap_secs,
    default_ci_memory, default_ci_memory_gib, default_grace_secs, ConfigError,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

/// A named GitLab forge's validated settings. Loading never reads a credential file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitlabConfig {
    /// GitLab REST API v4 base URL, without a trailing slash (default `https://gitlab.com/api/v4`).
    pub api_url: String,
    /// Absolute path to a GitLab Personal, Group, or Project Access Token file.
    pub token_file: PathBuf,
    /// Which projects will be eligible for intake.
    pub scope: GitlabScope,
    /// The required runner tag on `.gitlab-ci.yml` jobs.
    pub job_label: String,
    /// CPU counts offered by sizing tags (`cpu-N`).
    pub cpu_values: Vec<NonZeroU32>,
    /// Memory counts offered by sizing tags (`mem-N`), in GiB.
    pub memory_values_gib: Vec<NonZeroU32>,
    /// CPU count when no sizing tag specifies it.
    pub default_cpus: NonZeroU32,
    /// Memory in GiB when no sizing tag specifies it.
    pub default_memory_gib: NonZeroU32,
    /// Image containing `gitlab-runner`.
    pub image: String,
    /// Default job container image for `gitlab-runner`'s Docker executor when a job omits `image:`.
    #[serde(default = "default_gitlab_job_image")]
    pub default_job_image: String,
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
    /// Seconds between GitLab CI polls (default 5).
    #[serde(
        default = "default_gitlab_poll_interval_secs",
        rename = "poll_interval",
        with = "crate::duration_text::seconds"
    )]
    pub poll_interval_secs: u64,
    /// Accepted GitLab usernames for single-host launch eligibility (when no pool accept policy is set).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_actors: Vec<String>,
    /// Accepted GitLab branches/refs for single-host launch eligibility (when no pool accept policy is set).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_branches: Vec<String>,
    /// Accepted GitLab pipeline sources/events for single-host launch eligibility (defaults to `["push"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_events: Vec<String>,
}

const fn default_gitlab_poll_interval_secs() -> u64 {
    5
}

fn default_gitlab_job_image() -> String {
    "alpine:latest".to_owned()
}

/// GitLab intake scope: explicit projects or one group (including subgroups).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitlabScope {
    /// A nonempty list of project paths in `namespace/name` (or `group/subgroup/name`) form.
    Projects(Vec<String>),
    /// Projects belonging to this group (and its subgroups).
    Group(String),
}

struct GitlabTable<'a> {
    name: &'a str,
    table: toml::Table,
}

impl GitlabTable<'_> {
    fn error(&self, key: &str, problem: &str) -> ConfigError {
        ConfigError::InvalidForge {
            name: self.name.to_owned(),
            reason: format!("kind `gitlab`: `{key}` {problem}"),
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

    fn scope(&mut self) -> Result<GitlabScope, ConfigError> {
        let projects = self.take::<Vec<String>>("projects");
        let group = self.take::<String>("group");
        match (projects?, group?) {
            (Some(projects), None)
                if !projects.is_empty() && projects.iter().all(|p| valid_project_path(p)) =>
            {
                Ok(GitlabScope::Projects(projects))
            }
            (None, Some(group)) if valid_group_path(&group) => Ok(GitlabScope::Group(group)),
            (None, Some(_)) => Err(self.error("group", "must be a GitLab group path")),
            (Some(_), None) => Err(self.error(
                "projects",
                "must be a nonempty list of namespace/name project paths",
            )),
            _ => Err(self.error("projects", "set exactly one of `projects` and `group`")),
        }
    }

    fn api_url(&mut self) -> Result<String, ConfigError> {
        let Some(text) = self.take::<String>("api_url")? else {
            return Ok("https://gitlab.com/api/v4".to_owned());
        };
        let error = || {
            self.error(
                "api_url",
                "must be an HTTP(S) URL without credentials, query or fragment",
            )
        };
        let url = url::Url::parse(&text).map_err(|_redacted| error())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(error());
        }
        Ok(url.as_str().trim_end_matches('/').to_owned())
    }
}

fn absolute_file(path: &Path) -> bool {
    path.is_absolute() && path.file_name().is_some()
}

fn one_word(word: &str) -> bool {
    !word.is_empty() && !word.contains(char::is_whitespace)
}

fn valid_segment(segment: &str) -> bool {
    !matches!(segment, "" | "." | "..")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn valid_group_path(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(valid_segment)
}

fn valid_project_path(path: &str) -> bool {
    let mut parts = path.split('/');
    let first = parts.next();
    let second = parts.next();
    first.is_some_and(valid_segment)
        && second.is_some_and(valid_segment)
        && parts.all(valid_segment)
}

pub(super) fn parse(name: &str, table: toml::Table) -> Result<GitlabConfig, ConfigError> {
    let mut raw = GitlabTable { name, table };
    let ci_cap_secs = raw.seconds("ci_cap", default_ci_cap_secs())?;
    if ci_cap_secs == 0 {
        return Err(raw.error("ci_cap", "must be above zero"));
    }
    let token_file = raw.token_file();
    let scope = raw.scope();
    let job_label = raw.word("job_label")?;
    let image = raw.word("image")?;
    let default_job_image = raw
        .word("default_job_image")?
        .unwrap_or_else(default_gitlab_job_image);
    let api_url = raw.api_url()?;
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
    let poll_interval_secs = raw
        .take::<crate::duration_text::seconds::Text>("poll_interval")?
        .map(|value| value.0)
        .unwrap_or_else(default_gitlab_poll_interval_secs);
    if poll_interval_secs == 0 {
        return Err(raw.error("poll_interval", "must be above zero"));
    }
    let accept_actors = raw.words("accept_actors")?;
    let accept_branches = raw.words("accept_branches")?;
    let accept_events = raw.words("accept_events")?;
    if let Some(key) = raw.table.keys().next() {
        return Err(raw.error(key, "is not valid for this kind"));
    }
    Ok(GitlabConfig {
        api_url,
        job_label: job_label.ok_or_else(|| raw.error("job_label", "is required"))?,
        cpu_values,
        memory_values_gib,
        default_cpus,
        default_memory_gib,
        image: image.ok_or_else(|| raw.error("image", "is required"))?,
        default_job_image,
        network,
        extra_hosts,
        ca_file,
        valid_volumes,
        ci_cap_secs,
        grace_secs,
        freeze_cap_secs,
        poll_interval_secs,
        accept_actors,
        accept_branches,
        accept_events,
        token_file: token_file?,
        scope: scope?,
    })
}

fn nonzero_default(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("CI defaults are positive")
}

fn positive_defaults(values: Vec<u32>) -> Vec<NonZeroU32> {
    values.into_iter().map(nonzero_default).collect()
}
