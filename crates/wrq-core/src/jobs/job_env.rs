//! Environment declared by one container job. Debug output contains names only.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};

/// String variables supplied to Compose only; values are retained but never debug-printed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct JobEnv(BTreeMap<String, String>);

impl fmt::Debug for JobEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

impl From<BTreeMap<String, String>> for JobEnv {
    fn from(values: BTreeMap<String, String>) -> Self {
        Self(values)
    }
}

impl JobEnv {
    pub(crate) fn parse(value: &toml::Value) -> Result<Self, String> {
        let table = value.as_table().ok_or("env must be a string table")?;
        let mut env = BTreeMap::new();
        for (name, value) in table {
            let value = value
                .as_str()
                .ok_or_else(|| format!("environment `{name}` must be a string without NUL"))?;
            env.insert(name.clone(), value.to_owned());
        }
        let env = Self(env);
        env.validate()?;
        Ok(env)
    }

    /// Validate every variable name and value: `[A-Za-z_][A-Za-z0-9_]*`, no `WRQ_` prefix, no NUL
    /// bytes, and no reserved Docker/process variables.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in &self.0 {
            let valid = !name.is_empty()
                && !name.starts_with("WRQ_")
                && name.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit())
                });
            if !valid {
                return Err(format!("invalid environment name `{name}`; use [A-Za-z_][A-Za-z0-9_]* without the reserved WRQ_ prefix"));
            }
            if value.contains('\0') {
                return Err(format!("environment `{name}` must be a string without NUL"));
            }
        }
        self.validate_process()
    }

    /// Merge `overrides` on top of `self`, letting `overrides` win on duplicate keys.
    #[must_use]
    pub fn merge(&self, overrides: &Self) -> Self {
        let mut merged = self.0.clone();
        for (name, value) in &overrides.0 {
            merged.insert(name.clone(), value.clone());
        }
        Self(merged)
    }

    /// Refuse names that change Docker's endpoint, configuration or executable selection.
    /// Recheck saved environments before spawning Compose, including older attempts.
    pub fn validate_process(&self) -> Result<(), String> {
        if let Some(name) = self
            .0
            .keys()
            .find(|name| name.starts_with("DOCKER_") || matches!(name.as_str(), "HOME" | "PATH"))
        {
            return Err(format!(
                "environment name `{name}` controls Docker and is reserved for the runner"
            ));
        }
        Ok(())
    }

    /// Values for process spawning or durable storage. Callers must not log them.
    pub fn values(&self) -> &BTreeMap<String, String> {
        &self.0
    }

    /// Resolve the run's id once, preserving other text literally, and expose `WRQ_JOB_ID`.
    pub fn for_job(&self, id: &str) -> Self {
        let mut env: BTreeMap<String, String> = self
            .0
            .iter()
            .map(|(name, value)| (name.clone(), value.replace("${WRQ_JOB_ID}", id)))
            .collect();
        env.insert("WRQ_JOB_ID".into(), id.into());
        Self(env)
    }
}
