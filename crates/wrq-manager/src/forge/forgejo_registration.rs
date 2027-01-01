//! The runner registration secret, in either of the two formats Forgejo gives out.
//!
//! What `forgejo-runner` 13.2.0 reads (checked by running `one-job` in the pinned image): the
//! `.runner` JSON that `forgejo-runner register` writes (`uuid`, `token`, `address`, `labels`, …)
//! from its working directory, and `server.connections` of its config file, the format the Forgejo
//! UI hands out. Each alone is one connection and works; both together are refused ("server
//! connection conflict"), so a registration is mounted as `.runner` or merged into the config,
//! never both. `one-job` declares the labels of `runner.labels` in its config, or of the
//! connection's `labels`, and none of the `.runner` file: a `.runner` card, with labels or without,
//! announces none unless the config beside it holds them. Neither format the owner holds carries
//! labels, so wrq's config supplies them (a registration's own, when it has some, are kept).
//!
//! Errors say where the fault is (a line, a key) and never print a value of the file.
use anyhow::{Context, Result};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[path = "forgejo_snapshot.rs"]
mod snapshot;

/// Which of the two formats a registration file is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The `.runner` JSON of `forgejo-runner register`.
    Runner,
    /// The `server.connections` YAML of a runner created in the Forgejo UI.
    Connections,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Runner => "`.runner` JSON",
            Self::Connections => "`server.connections` YAML",
        })
    }
}

/// A parsed registration: the instance and runner it names, and the token, which only
/// [`Registration::token`] gives out and no `Debug` or `Display` shows.
#[derive(Clone, PartialEq, Eq)]
pub struct Registration {
    /// The format of the file.
    pub format: Format,
    /// The Forgejo instance's address (`url`, or `address` in the `.runner` file).
    pub instance: String,
    /// The runner's uuid.
    pub uuid: String,
    /// The labels the registration carries itself (`<label>:docker://<image>`), empty if none.
    pub labels: Vec<String>,
    token: String,
    runner_id: Option<u64>,
    runner_name: Option<String>,
    ephemeral: Option<bool>,
    connection_name: Option<String>,
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registration")
            .field("format", &self.format)
            .field("instance", &self.instance)
            .field("uuid", &self.uuid)
            .finish_non_exhaustive()
    }
}

// Parser messages can contain arbitrary input (for example, a duplicate YAML key).
#[derive(Debug, thiserror::Error)]
#[error("the {format} is malformed at line {line}")]
struct Malformed {
    format: Format,
    line: usize,
}

impl Registration {
    /// The runner token.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Read a registration from a host file with mode 600.
    pub fn read(path: &Path) -> Result<Self> {
        let text = Self::read_text(path)?;
        Self::parse(&text)
    }

    /// Read the raw UTF-8 text of a Forgejo registration file (regular file, mode 600, non-blocking).
    pub(crate) fn read_text(path: &Path) -> Result<String> {
        // Opening a FIFO for reading can block before its descriptor can be checked.
        let mut file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .context("cannot open the Forgejo registration file, which must be a regular file with mode 600")?;
        let metadata = file
            .metadata()
            .context("cannot inspect the Forgejo registration file")?;
        anyhow::ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o600,
            "the Forgejo registration file must be a regular file with mode 600"
        );
        let mut text = String::new();
        file.read_to_string(&mut text)
            .context("cannot read the Forgejo registration file")?;
        Ok(text)
    }

    /// Resolve the wire reference on this runner. Never expose file contents in a start error.
    pub(crate) fn read_named(name: &str) -> Result<(PathBuf, Self)> {
        anyhow::ensure!(
            wrq_core::ForgejoConfig::valid_registration_secret(name),
            "invalid Forgejo registration secret name"
        );
        let dir = std::env::var_os("WRQ_RUNNER_SECRETS_DIR")
            .map_or_else(|| PathBuf::from("/run/secrets"), PathBuf::from);
        let path = dir.join(name);
        let registration = Self::read(&path)
            .map_err(|_| anyhow::anyhow!("cannot read Forgejo registration secret {name:?}"))?;
        Ok((path, registration))
    }

    /// Start failures may cross the runner RPC. Keep syntax locations but not connection names.
    pub(crate) fn parse_for_start(text: &str, source: &str) -> Result<Self> {
        Self::parse(text).map_err(|error| {
            if let Some(location) = error.downcast_ref::<Malformed>() {
                anyhow::anyhow!("cannot parse {source}: {location}")
            } else {
                anyhow::anyhow!("cannot parse {source}")
            }
        })
    }

    /// Detect the format of `text` (JSON when it opens with `{`, else YAML) and read it.
    pub fn parse(text: &str) -> Result<Self> {
        if text.trim_start().starts_with('{') {
            let value: serde_json::Value =
                serde_json::from_str(text).map_err(|error| Malformed {
                    format: Format::Runner,
                    line: error.line(),
                })?;
            Ok(Self {
                format: Format::Runner,
                instance: field(&value, "address")?,
                uuid: field(&value, "uuid")?,
                labels: value
                    .get("labels")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                token: field(&value, "token")?,
                runner_id: value.get("id").and_then(serde_json::Value::as_u64),
                runner_name: value
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                ephemeral: value.get("ephemeral").and_then(serde_json::Value::as_bool),
                connection_name: None,
            })
        } else {
            let value: serde_norway::Value = serde_norway::from_str(text).map_err(|error| {
                if let Some(location) = error.location() {
                    anyhow::Error::new(Malformed {
                        format: Format::Connections,
                        line: location.line(),
                    })
                } else {
                    anyhow::anyhow!("the `server.connections` YAML is malformed")
                }
            })?;
            let connections = value
                .get("server")
                .and_then(|server| server.get("connections"))
                .and_then(serde_norway::Value::as_mapping)
                .context("the registration has no `server.connections` mapping")?;
            anyhow::ensure!(
                connections.len() == 1,
                "`server.connections` must name exactly one connection, it names {}",
                connections.len()
            );
            let (name, connection) = connections.iter().next().context("no connection")?;
            let name = name.as_str().unwrap_or("?");
            let key = |key: &str| {
                connection
                    .get(key)
                    .and_then(serde_norway::Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
                    .with_context(|| format!("`server.connections.{name}.{key}` is missing"))
            };
            Ok(Self {
                format: Format::Connections,
                instance: key("url")?,
                uuid: key("uuid")?,
                labels: connection
                    .get("labels")
                    .and_then(serde_norway::Value::as_sequence)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_norway::Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                token: key("token")?,
                runner_id: None,
                runner_name: None,
                ephemeral: None,
                connection_name: Some(name.to_owned()),
            })
        }
    }
}

/// A non-empty string field of the `.runner` JSON.
fn field(value: &serde_json::Value, key: &str) -> Result<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .with_context(|| format!("the `.runner` JSON has no `{key}` string"))
}
