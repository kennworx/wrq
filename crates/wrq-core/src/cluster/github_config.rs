use super::{
    default_ci_cap_secs, default_ci_cpu, default_ci_cpus, default_ci_freeze_cap_secs,
    default_ci_memory, default_ci_memory_gib, default_grace_secs, ConfigError,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    num::{NonZeroU32, NonZeroU64},
    path::{Path, PathBuf},
};

/// A named GitHub forge's validated settings. Loading never reads a credential file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubConfig {
    /// GitHub REST API base URL, without a trailing slash.
    pub api_url: String,
    /// Credential file reference; no secret contents are stored here.
    pub auth: GithubAuth,
    /// Which repositories will be eligible for intake.
    pub scope: GithubScope,
    /// Routing label for the ordinary runner. The optional KVM route adds `-kvm`.
    pub job_label: String,
    /// CPU counts offered by sizing labels.
    pub cpu_values: Vec<NonZeroU32>,
    /// Memory counts offered by sizing labels, in GiB.
    pub memory_values_gib: Vec<NonZeroU32>,
    /// CPU count when no sizing label specifies it.
    pub default_cpus: NonZeroU32,
    /// Memory in GiB when no sizing label specifies it.
    pub default_memory_gib: NonZeroU32,
    /// Image containing the GitHub Actions runner.
    pub image: String,
    /// Dedicated runner image allowed to use `/dev/kvm` for the separate KVM route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kvm_image: Option<String>,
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
    /// Reuse a runner registration across one-job containers instead of using GitHub JIT.
    #[serde(default)]
    pub reuse_registration: bool,
    /// GitHub runner group ID (default 1).
    #[serde(default = "default_github_runner_group_id")]
    pub runner_group_id: NonZeroU64,
    /// Seconds between GitHub Actions polls (default 5).
    #[serde(
        default = "default_github_poll_interval_secs",
        rename = "poll_interval",
        with = "crate::duration_text::seconds"
    )]
    pub poll_interval_secs: u64,
    /// Accepted GitHub actors for single-host launch eligibility (when no pool accept policy is set).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_actors: Vec<String>,
    /// Accepted GitHub branches for single-host launch eligibility (when no pool accept policy is set).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_branches: Vec<String>,
}

const fn default_github_poll_interval_secs() -> u64 {
    5
}

const fn default_github_runner_group_id() -> NonZeroU64 {
    NonZeroU64::MIN
}

/// One source of GitHub credentials, given only by file reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubAuth {
    /// An API token at this absolute path.
    TokenFile(PathBuf),
    /// A GitHub App installation and its private key file.
    App {
        /// The App's numeric ID.
        app_id: NonZeroU64,
        /// The installation's numeric ID.
        installation_id: NonZeroU64,
        /// Absolute path to the App's private key.
        app_key_file: PathBuf,
    },
}

/// GitHub intake scope: explicit repositories or one organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubScope {
    /// A nonempty list of repositories in `owner/name` form.
    Repositories(Vec<String>),
    /// Repositories belonging to this organization.
    Organization(String),
}

struct GithubTable<'a> {
    name: &'a str,
    table: toml::Table,
}

impl GithubTable<'_> {
    fn error(&self, key: &str, problem: &str) -> ConfigError {
        ConfigError::InvalidForge {
            name: self.name.to_owned(),
            reason: format!("kind `github`: `{key}` {problem}"),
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

    fn auth(&mut self) -> Result<GithubAuth, ConfigError> {
        let token = self.take::<PathBuf>("token_file");
        let app_id = self.take("app_id");
        let installation_id = self.take("installation_id");
        let app_key = self.take::<PathBuf>("app_key_file");
        match (token?, app_id?, installation_id?, app_key?) {
            (Some(path), None, None, None) if absolute_file(&path) => {
                Ok(GithubAuth::TokenFile(path))
            }
            (Some(_), None, None, None) => {
                Err(self.error("token_file", "must be an absolute file path"))
            }
            (Some(_), _, _, _) => Err(self.error("token_file", "cannot be combined with App keys")),
            (None, Some(app_id), Some(installation_id), Some(app_key_file))
                if absolute_file(&app_key_file) =>
            {
                Ok(GithubAuth::App {
                    app_id,
                    installation_id,
                    app_key_file,
                })
            }
            (None, Some(_), Some(_), Some(_)) => {
                Err(self.error("app_key_file", "must be an absolute file path"))
            }
            (None, _, _, _) => Err(self.error(
                "token_file",
                "is required unless `app_id`, `installation_id` and `app_key_file` are all set",
            )),
        }
    }

    fn scope(&mut self) -> Result<GithubScope, ConfigError> {
        let repositories = self.take::<Vec<String>>("repositories");
        let organization = self.take::<String>("organization");
        match (repositories?, organization?) {
            (Some(repositories), None)
                if !repositories.is_empty()
                    && repositories.iter().all(|repo| {
                        repo.split_once('/')
                            .is_some_and(|(owner, name)| valid_owner(owner) && valid_repo(name))
                    }) =>
            {
                Ok(GithubScope::Repositories(repositories))
            }
            (None, Some(name)) if valid_owner(&name) => Ok(GithubScope::Organization(name)),
            (None, Some(_)) => {
                Err(self.error("organization", "must be a GitHub organization name"))
            }
            (Some(_), None) => Err(self.error(
                "repositories",
                "must be a nonempty list of owner/name repositories",
            )),
            _ => Err(self.error(
                "repositories",
                "set exactly one of `repositories` and `organization`",
            )),
        }
    }

    fn api_url(&mut self) -> Result<String, ConfigError> {
        let Some(text) = self.take::<String>("api_url")? else {
            return Ok("https://api.github.com".to_owned());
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

fn valid_owner(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn valid_repo(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn parse(name: &str, table: toml::Table) -> Result<GithubConfig, ConfigError> {
    let mut raw = GithubTable { name, table };
    let ci_cap_secs = raw.seconds("ci_cap", default_ci_cap_secs())?;
    if ci_cap_secs == 0 {
        return Err(raw.error("ci_cap", "must be above zero"));
    }
    // Decode the credential keys before checking leftovers, but report an unknown key
    // before a missing credential (for example, if `token` was used instead of `token_file`).
    let auth = raw.auth();
    let scope = raw.scope();
    let job_label = raw.word("job_label")?;
    let image = raw.word("image")?;
    let kvm_image = raw.word("kvm_image")?;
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
    let reuse_registration = raw.take("reuse_registration")?.unwrap_or(false);
    let runner_group_id = raw
        .take("runner_group_id")?
        .unwrap_or_else(default_github_runner_group_id);
    let poll_interval_secs = raw
        .take::<crate::duration_text::seconds::Text>("poll_interval")?
        .map(|value| value.0)
        .unwrap_or_else(default_github_poll_interval_secs);
    if poll_interval_secs == 0 {
        return Err(raw.error("poll_interval", "must be above zero"));
    }
    let accept_actors = raw.words("accept_actors")?;
    let accept_branches = raw.words("accept_branches")?;
    if let Some(key) = raw.table.keys().next() {
        return Err(raw.error(key, "is not valid for this kind"));
    }
    Ok(GithubConfig {
        api_url,
        job_label: job_label.ok_or_else(|| raw.error("job_label", "is required"))?,
        cpu_values,
        memory_values_gib,
        default_cpus,
        default_memory_gib,
        image: image.ok_or_else(|| raw.error("image", "is required"))?,
        kvm_image,
        network,
        extra_hosts,
        ca_file,
        valid_volumes,
        ci_cap_secs,
        grace_secs,
        freeze_cap_secs,
        reuse_registration,
        runner_group_id,
        poll_interval_secs,
        accept_actors,
        accept_branches,
        auth: auth?,
        scope: scope?,
    })
}

fn nonzero_default(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).expect("CI defaults are positive")
}

fn positive_defaults(values: Vec<u32>) -> Vec<NonZeroU32> {
    values.into_iter().map(nonzero_default).collect()
}
