//! TLA declarations and host submission policy. Configuration headers carry tlcq's expectations.
use crate::{JobEnv, Kind, Size, Timeout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlaCfg {
    /// A configuration using job defaults.
    Name(String),
    /// A configuration with its own overrides.
    Table(CfgTable),
}

impl<'de> Deserialize<'de> for TlaCfg {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct TlaCfgVisitor;

        impl<'de> serde::de::Visitor<'de> for TlaCfgVisitor {
            type Value = TlaCfg;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a configuration filename string or a configuration table")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(TlaCfg::Name(value.to_owned()))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                CfgTable::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(TlaCfg::Table)
            }
        }

        deserializer.deserialize_any(TlaCfgVisitor)
    }
}

/// Typed TLC simulation parameters (`-simulate`, `-depth`, `-seed`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Simulate {
    /// Maximum trace depth (`-depth`).
    pub depth: Option<u32>,
    /// Maximum number of traces (`-simulate num=<n>`).
    pub num: Option<u64>,
    /// Deterministic RNG seed (`-seed`); when omitted, TLC picks a fresh seed and results are not cached.
    pub seed: Option<i64>,
}

impl Simulate {
    /// Merge per-configuration simulation overrides onto job defaults field by field.
    #[must_use]
    pub fn merge(self, overrides: Self) -> Self {
        Self {
            depth: overrides.depth.or(self.depth),
            num: overrides.num.or(self.num),
            seed: overrides.seed.or(self.seed),
        }
    }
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
    /// Extra files relative to `model_dir` to bundle alongside `TlaJob::extra_files`.
    #[serde(default)]
    pub extra_files: Vec<PathBuf>,
    /// Per-configuration environment variables merged over `TlaJob::env`.
    #[serde(default)]
    pub env: JobEnv,
    /// Optional TLC simulation mode overriding `TlaJob::simulate`.
    pub simulate: Option<Simulate>,
    /// Optional TLC `-continue` flag overriding `TlaJob::continue_on_error`.
    pub continue_on_error: Option<bool>,
    /// Optional TLC `-coverage <minutes>` interval overriding `TlaJob::coverage`.
    pub coverage: Option<u32>,
}

/// Resolved settings for one configuration with `TlaJob` defaults merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlaCfgSettings {
    /// Effective start size.
    pub size: Option<Size>,
    /// Effective checker engine.
    pub engine: Engine,
    /// Effective running time cap.
    pub timeout: Option<Timeout>,
    /// Effective tlx automatic symmetry setting.
    pub autosymmetry: bool,
    /// Deduplicated, sorted extra files relative to `model_dir`.
    pub extra_files: Vec<PathBuf>,
    /// Effective environment variables (`CfgTable::env` overrides `TlaJob::env`).
    pub env: JobEnv,
    /// Effective TLC simulation parameters.
    pub simulate: Option<Simulate>,
    /// Effective TLC `-continue` flag.
    pub continue_on_error: bool,
    /// Effective TLC `-coverage` interval in minutes.
    pub coverage: Option<u32>,
}

impl TlaCfgSettings {
    /// Canonical checker options included in the content id alongside `tlc_opts`.
    #[must_use]
    pub fn identity_options(&self, tlc_opts: &[String]) -> Vec<String> {
        let mut options = tlc_opts.to_vec();
        for (name, value) in self.env.values() {
            options.push(format!("env:{name}:{}", crate::sha256(value.as_bytes())));
        }
        if let Some(sim) = self.simulate {
            options.push(format!(
                "simulate:depth={:?}:num={:?}:seed={:?}",
                sim.depth, sim.num, sim.seed
            ));
        }
        if self.continue_on_error {
            options.push("continue_on_error:true".into());
        }
        if let Some(minutes) = self.coverage {
            options.push(format!("coverage:{minutes}"));
        }
        options
    }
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
    /// Extra files relative to `model_dir` bundled into every configuration archive.
    #[serde(default)]
    pub extra_files: Vec<PathBuf>,
    /// Environment variables passed to the checker process (overridden per-cfg).
    #[serde(default)]
    pub env: JobEnv,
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
    /// Optional TLC simulation mode (`engine = "tlc"` only).
    pub simulate: Option<Simulate>,
    /// Pass `-continue` to TLC (`engine = "tlc"` only).
    #[serde(default)]
    pub continue_on_error: bool,
    /// Pass `-coverage <minutes>` to TLC (`engine = "tlc"` only).
    pub coverage: Option<u32>,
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

    /// Full resolved settings for this configuration with `job` defaults merged.
    #[must_use]
    pub fn resolved_settings(&self, job: &TlaJob) -> TlaCfgSettings {
        let (size, engine, timeout, autosymmetry) = self.settings(job);
        match self {
            Self::Name(_) => TlaCfgSettings {
                size,
                engine,
                timeout,
                autosymmetry,
                extra_files: dedup_paths(&job.extra_files, &[]),
                env: job.env.clone(),
                simulate: job.simulate,
                continue_on_error: job.continue_on_error,
                coverage: job.coverage,
            },
            Self::Table(table) => TlaCfgSettings {
                size,
                engine,
                timeout,
                autosymmetry,
                extra_files: dedup_paths(&job.extra_files, &table.extra_files),
                env: job.env.merge(&table.env),
                simulate: match (job.simulate, table.simulate) {
                    (Some(base), Some(over)) => Some(base.merge(over)),
                    (base, over) => over.or(base),
                },
                continue_on_error: table.continue_on_error.unwrap_or(job.continue_on_error),
                coverage: table.coverage.or(job.coverage),
            },
        }
    }
}

pub(crate) enum TlaValidateError {
    Invalid(String),
    UnsupportedEngine {
        cfg: String,
        field: &'static str,
        engine: &'static str,
        suggestion: &'static str,
    },
}

fn dedup_paths(base: &[PathBuf], extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut set = BTreeSet::new();
    for path in base.iter().chain(extra.iter()) {
        set.insert(path.clone());
    }
    set.into_iter().collect()
}

pub(crate) fn validate_extra_file(path: &Path) -> Result<(), String> {
    let Some(raw) = path.to_str() else {
        return Err("extra_files entry must be valid UTF-8".into());
    };
    if raw.is_empty() || raw.contains('\\') || !crate::is_safe_model_path(raw) {
        return Err(format!(
            "extra_files entry {raw:?} must be a safe relative path without `.` or `..`"
        ));
    }
    if raw == "job.cfg" {
        return Err("extra_files cannot overwrite `job.cfg`".into());
    }
    if !raw.contains('/') && path.extension().is_some_and(|ext| ext == "tla") {
        return Err(format!(
            "extra_files entry {raw:?} is already bundled as a top-level .tla module"
        ));
    }
    Ok(())
}

fn validate_simulate(sim: Simulate) -> Result<(), String> {
    if sim.depth == Some(0) {
        return Err("simulate.depth must be at least 1".into());
    }
    if sim.num == Some(0) {
        return Err("simulate.num must be at least 1".into());
    }
    Ok(())
}

fn validate_tla_env(env: &JobEnv) -> Result<(), String> {
    env.validate()?;
    if let Some(name) = env.values().keys().find(|name| {
        matches!(
            name.as_str(),
            "JAVA_TOOL_OPTIONS"
                | "_JAVA_OPTIONS"
                | "JDK_JAVA_OPTIONS"
                | "CLASSPATH"
                | "LD_PRELOAD"
                | "LD_LIBRARY_PATH"
        )
    }) {
        return Err(format!(
            "environment name `{name}` controls the checker JVM or linker and is reserved"
        ));
    }
    Ok(())
}

fn validate_cfg_table(table: &CfgTable) -> Result<(), String> {
    validate_tla_env(&table.env)?;
    for path in &table.extra_files {
        validate_extra_file(path)?;
    }
    if let Some(sim) = table.simulate {
        validate_simulate(sim)?;
    }
    Ok(())
}

fn validate_engine_options(
    cfg_name: &str,
    resolved: &TlaCfgSettings,
) -> Result<(), TlaValidateError> {
    if resolved.engine == Engine::Tlc && !resolved.autosymmetry {
        return Err(TlaValidateError::Invalid(format!(
            "cfg {cfg_name:?}: autosymmetry = false is not supported with engine = \"tlc\""
        )));
    }
    if resolved.engine == Engine::Tlx {
        let unsupported = if resolved.simulate.is_some() {
            Some("simulate")
        } else if resolved.continue_on_error {
            Some("continue_on_error")
        } else if resolved.coverage.is_some() {
            Some("coverage")
        } else {
            None
        };
        if let Some(field) = unsupported {
            return Err(TlaValidateError::UnsupportedEngine {
                cfg: cfg_name.to_owned(),
                field,
                engine: "tlx",
                suggestion: "tlc",
            });
        }
    }
    Ok(())
}

impl TlaJob {
    /// Validate module names, configurations and the deterministic option allowlist.
    pub(crate) fn validate(&mut self) -> Result<(), TlaValidateError> {
        if self.spec.is_empty()
            || !self
                .spec
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(TlaValidateError::Invalid(
                "spec must be a module name (letters, digits and _)".into(),
            ));
        }
        if self.cfgs.is_empty() || self.cfgs.iter().any(|cfg| cfg.name().is_empty()) {
            return Err(TlaValidateError::Invalid(
                "cfgs must name at least one configuration".into(),
            ));
        }
        validate_tla_env(&self.env).map_err(TlaValidateError::Invalid)?;
        for path in &self.extra_files {
            validate_extra_file(path).map_err(TlaValidateError::Invalid)?;
        }
        if let Some(sim) = self.simulate {
            validate_simulate(sim).map_err(TlaValidateError::Invalid)?;
        }
        let mut names = BTreeSet::new();
        for cfg in &self.cfgs {
            if !names.insert(cfg.name()) {
                return Err(TlaValidateError::Invalid(format!(
                    "cfgs contains duplicate configuration name {:?}",
                    cfg.name()
                )));
            }
            if let TlaCfg::Table(table) = cfg {
                validate_cfg_table(table).map_err(TlaValidateError::Invalid)?;
            }
            let resolved = cfg.resolved_settings(self);
            validate_engine_options(cfg.name(), &resolved)?;
        }
        check_tlc_opts(&mut self.tlc_opts).map_err(TlaValidateError::Invalid)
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
