//! TLA declarations and host submission policy. Configuration headers carry tlcq's expectations.
use crate::{Kind, Size, Timeout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// The model checker, whose identity separates cached results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// The default checker.
    #[default]
    Tlx,
    /// TLC, from the versioned jars.
    Tlc,
}

/// A configuration, as a filename or a table overriding job defaults.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum TlaCfg {
    /// A configuration using job defaults.
    Name(String),
    /// A configuration with its own overrides.
    Table(CfgTable),
}

/// Configuration overrides; timeout, size and automatic symmetry affect execution, not the content id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CfgTable {
    /// Configuration path, relative to the model directory.
    pub name: String,
    /// Optional declared size.
    pub size: Option<Size>,
    /// Optional checker.
    pub engine: Option<Engine>,
    /// Override the job's automatic symmetry setting for tlx.
    pub autosymmetry: Option<bool>,
    /// Optional running time cap.
    pub timeout: Option<Timeout>,
}

/// A named TLA job in the job file. Paths are resolved by the client.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlaJob {
    #[serde(rename = "kind")]
    pub(crate) _kind: Kind,
    /// Model directory, relative to the job file; defaults to its directory.
    #[serde(default = "model_dir")]
    pub model_dir: PathBuf,
    /// Spec module name without .tla.
    pub spec: String,
    /// Explicit configurations, one submitted job each.
    pub cfgs: Vec<TlaCfg>,
    /// Module directories, relative to the model directory.
    #[serde(default)]
    pub extends: Vec<PathBuf>,
    /// Declared start size; absent means small for a new job.
    pub size: Option<Size>,
    /// Checker, tlx by default.
    #[serde(default)]
    pub engine: Engine,
    /// Let tlx detect symmetry automatically (on by default).
    #[serde(default = "autosymmetry_default")]
    pub autosymmetry: bool,
    /// Optional running time cap.
    pub timeout: Option<Timeout>,
    /// Optional queue priority.
    pub priority: Option<u32>,
    /// Opt in to a rerun when fenced placement supports this kind.
    #[serde(default)]
    pub rerun_on_loss: bool,
    /// Deterministic TLC options; currently only -deadlock.
    #[serde(default)]
    pub tlc_opts: Vec<String>,
}

const fn autosymmetry_default() -> bool {
    true
}

fn model_dir() -> PathBuf {
    PathBuf::from(".")
}

/// A Quint model-checking declaration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuintJob {
    #[serde(rename = "kind")]
    pub(crate) _kind: Kind,
    /// Path to the Quint model, relative to the job file.
    pub model: PathBuf,
    /// Main Quint module.
    pub module: String,
    /// Initial-state operator.
    pub init: String,
    /// Transition operator.
    pub step: String,
    /// Invariants to check.
    pub invariants: Vec<String>,
    /// Optional temporal property.
    pub temporal: Option<String>,
    /// Optional TLA+ state constraint.
    pub constraint: Option<String>,
    /// Expected violated property; otherwise all checks must pass.
    pub must_fail: Option<String>,
    /// Checker, tlx by default.
    #[serde(default)]
    pub engine: Engine,
    /// Optional start size.
    pub size: Option<Size>,
    /// Optional running time cap.
    pub timeout: Option<Timeout>,
    /// Optional queue priority.
    pub priority: Option<u32>,
    /// Opt in to a rerun when fenced placement supports this kind.
    #[serde(default)]
    pub rerun_on_loss: bool,
    /// Deterministic TLC options; currently only -deadlock.
    #[serde(default)]
    pub tlc_opts: Vec<String>,
}

/// Refuse any option but `-deadlock`, then sort and deduplicate so equal jobs hash alike.
fn check_tlc_opts(opts: &mut Vec<String>) -> Result<(), String> {
    if let Some(bad) = opts.iter().find(|o| o.as_str() != "-deadlock") {
        return Err(format!(
            "TLC option {bad:?} is not allowed (allowed: -deadlock)"
        ));
    }
    opts.sort();
    opts.dedup();
    Ok(())
}

impl QuintJob {
    /// Stable checking options included in the content id.
    pub fn identity_options(&self, model: &str) -> Vec<String> {
        let mut options = vec![format!("model:{model}")];
        for (key, value) in [
            ("init", Some(&self.init)),
            ("step", Some(&self.step)),
            ("temporal", self.temporal.as_ref()),
            ("constraint", self.constraint.as_ref()),
            ("must_fail", self.must_fail.as_ref()),
        ] {
            if let Some(value) = value {
                options.push(format!("{key}:{}:{value}", value.len()));
            }
        }
        for invariant in &self.invariants {
            options.push(format!("invariant:{}:{invariant}", invariant.len()));
        }
        options.extend(self.tlc_opts.iter().map(|opt| format!("tlc_opt:{opt}")));
        options
    }

    /// The generated checker property corresponding to the declared expectation.
    pub fn checker_expectation(&self) -> Expectation {
        match &self.must_fail {
            None => Expectation::Pass,
            Some(name) if self.temporal.as_ref() == Some(name) => {
                Expectation::Fail("q_temporalProps".into())
            }
            Some(name) => Expectation::Fail(format!("q_inv_{name}")),
        }
    }

    pub(crate) fn validate(&mut self) -> Result<(), String> {
        if self.model.extension().is_none_or(|ext| ext != "qnt") {
            return Err("model must name a .qnt file".into());
        }
        let identifier = |name: &str| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        if !identifier(&self.module)
            || !identifier(&self.init)
            || !identifier(&self.step)
            || self.invariants.iter().any(|name| !identifier(name))
            || self.temporal.as_ref().is_some_and(|name| !identifier(name))
        {
            return Err("Quint module and operator names must contain letters, digits or _".into());
        }
        if self.must_fail.as_ref().is_some_and(|name| {
            !self.invariants.contains(name) && self.temporal.as_ref() != Some(name)
        }) {
            return Err("must_fail must name a declared invariant or temporal property".into());
        }
        if self
            .temporal
            .as_ref()
            .is_some_and(|name| self.invariants.contains(name))
        {
            return Err("temporal property must have a distinct name from invariants".into());
        }
        check_tlc_opts(&mut self.tlc_opts)
    }
}

impl TlaCfg {
    /// Configuration filename.
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Table(table) => &table.name,
        }
    }

    /// Size, checker, timeout and automatic symmetry with job defaults applied.
    pub fn settings(&self, job: &TlaJob) -> (Option<Size>, Engine, Option<Timeout>, bool) {
        match self {
            Self::Name(_) => (job.size, job.engine, job.timeout, job.autosymmetry),
            Self::Table(table) => (
                table.size.or(job.size),
                table.engine.unwrap_or(job.engine),
                table.timeout.or(job.timeout),
                table.autosymmetry.unwrap_or(job.autosymmetry),
            ),
        }
    }
}

impl TlaJob {
    /// Validate module names, configurations and the deterministic option allowlist.
    pub(crate) fn validate(&mut self) -> Result<(), String> {
        if self.spec.is_empty()
            || !self
                .spec
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("spec must be a module name (letters, digits and _)".into());
        }
        if self.cfgs.is_empty() || self.cfgs.iter().any(|cfg| cfg.name().is_empty()) {
            return Err("cfgs must name at least one configuration".into());
        }
        let mut names = BTreeSet::new();
        for cfg in &self.cfgs {
            if !names.insert(cfg.name()) {
                return Err(format!(
                    "cfgs contains duplicate configuration name {:?}",
                    cfg.name()
                ));
            }
            let (_, engine, _, autosymmetry) = cfg.settings(self);
            if engine == Engine::Tlc && !autosymmetry {
                return Err(format!(
                    "cfg {:?}: autosymmetry = false is not supported with engine = \"tlc\"",
                    cfg.name()
                ));
            }
        }
        check_tlc_opts(&mut self.tlc_opts)
    }
}

/// Host policy and engine versions advertised before packaging. Missing identities refuse submit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TlaPolicy {
    /// Refuse foreground TLA and Quint jobs; default true.
    pub refuse_run: bool,
    /// Maximum uncompressed file bytes, default 16 MiB.
    pub max_bytes: u64,
    /// Maximum file count, default 2000.
    pub max_entries: usize,
    /// Multiplier on the last finished duration when choosing an undeclared start size.
    pub history_factor: u32,
    /// Revision the host's tlx image is built from.
    pub tlx_rev: Option<String>,
    /// Version of the host's TLC jars.
    pub jar_version: Option<String>,
}

impl Default for TlaPolicy {
    fn default() -> Self {
        Self {
            refuse_run: true,
            max_bytes: 16 * 1024 * 1024,
            max_entries: 2000,
            history_factor: 1,
            tlx_rev: None,
            jar_version: None,
        }
    }
}

impl TlaPolicy {
    /// Identity of the pinned Quint compiler and the selected checker.
    pub fn quint_identity(&self, engine: Engine) -> Option<String> {
        let checker = self.identity(engine)?;
        let tlx = self.identity(Engine::Tlx)?;
        let checker = if engine == Engine::Tlc {
            format!("{checker}; {tlx}")
        } else {
            checker
        };
        Some(format!(
            "{checker}; quint {}; apalache {}",
            include_str!("../../../../just/deps/quint.rev").trim(),
            include_str!("../../../../just/deps/apalache.version").trim()
        ))
    }

    /// The selected engine's identity, absent until the host has configured that engine.
    pub fn identity(&self, engine: Engine) -> Option<String> {
        let (name, version) = match engine {
            Engine::Tlx => ("tlx", &self.tlx_rev),
            Engine::Tlc => ("tlc", &self.jar_version),
        };
        version
            .as_ref()
            .filter(|v| !v.trim().is_empty())
            .map(|v| format!("{name} {}", v.trim()))
    }
}

/// The selection and engine identity submitted with a packaged configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaInput {
    /// Configuration path in the declaration; not in the content id.
    pub configuration: String,
    /// Explicit size override, ahead of configuration and job defaults.
    pub size: Option<Size>,
    /// Checker name and immutable version advertised by the host.
    pub identity: String,
}

/// The expected result, carried by the configuration's leading comments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expectation {
    /// The model must pass every check.
    Pass,
    /// The model must fail the named property (or deadlock).
    Fail(String),
}

/// Read tlcq's first `must fail <Property>` in leading, unindented configuration comments.
pub fn tla_expectation(cfg: &str) -> Expectation {
    cfg.lines()
        .take_while(|line| line.starts_with("\\*"))
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            lower.match_indices("must fail").find_map(|(at, matched)| {
                let rest = line.get(at + matched.len()..)?;
                let trimmed = rest.trim_start_matches([' ', '\t']);
                if trimmed.len() == rest.len() {
                    return None;
                }
                let word: String = trimmed
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if word.is_empty() {
                    None
                } else {
                    Some(Expectation::Fail(
                        if word.eq_ignore_ascii_case("deadlock") {
                            "deadlock".into()
                        } else {
                            word
                        },
                    ))
                }
            })
        })
        .unwrap_or(Expectation::Pass)
}
