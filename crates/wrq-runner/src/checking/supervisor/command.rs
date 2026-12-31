//! Immutable supervisor requests and checker commands.
//! Maps admitted resources, recovery state and typed options to engine arguments.

use super::{checkpoint_interval, Deserialize, Duration, Engine, Path, PathBuf, Serialize};

/// The admitted resources and immutable checking inputs passed to `wrq exec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecRequest {
    /// Quint preparation inputs, absent for TLA jobs.
    #[serde(default)]
    pub quint: Option<QuintPrepare>,
    /// Retained level samples from earlier attempts of this check.
    #[serde(default)]
    pub prior_levels: Vec<crate::LevelRecord>,
    /// Known running time in earlier attempts; queued and paused time never enter this counter.
    #[serde(default)]
    pub prior_running_ms: u64,
    /// Resources and fingerprint function used by a kept checkpoint, when recovering.
    #[serde(default)]
    pub recovery: Option<Recovery>,
    /// Selected checker.
    pub engine: Engine,
    /// Let tlx detect symmetry automatically; older requests leave it on.
    #[serde(default = "autosymmetry_default")]
    pub autosymmetry: bool,
    /// Model module, without extension.
    pub spec: String,
    /// Validated deterministic checker options.
    pub options: Vec<String>,
    /// Number of assigned CPUs, used as the checker thread count.
    pub cpus: u32,
    /// Hard container memory limit in MiB; also tlx's maximum memory.
    pub memory_mib: u64,
    /// Running time cap in seconds.
    pub cap_secs: u64,
    /// The most disk, in bytes, that `state/scratch`, `state/recover` and `state/emit` may take
    /// together; the supervisor stops the engine there. `None`: no cap.
    #[serde(default)]
    pub disk_cap_bytes: Option<u64>,
    /// Checker identity included in the content id.
    pub identity: String,
    /// Optional TLC simulation parameters (`engine = "tlc"` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulate: Option<wrq_core::Simulate>,
    /// Pass `-continue` to TLC (`engine = "tlc"` only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_error: bool,
    /// Pass `-coverage <minutes>` to TLC (`engine = "tlc"` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<u32>,
    /// Validated environment variables applied to the checker process.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub env: std::collections::BTreeMap<String, String>,
}

pub(super) const fn autosymmetry_default() -> bool {
    true
}

/// Inputs used to emit a Quint model into a checker directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuintPrepare {
    /// Model path inside the packaged model directory.
    pub model: PathBuf,
    /// Quint main module.
    pub module: String,
    /// Initial-state operator.
    pub init: String,
    /// Transition operator.
    pub step: String,
    /// Invariants to check.
    pub invariants: Vec<String>,
    /// Optional temporal property.
    pub temporal: Option<String>,
    /// Optional TLA+ constraint.
    pub constraint: Option<String>,
}

pub(crate) fn quint_command(request: &ExecRequest, root: &Path) -> Option<(String, Vec<String>)> {
    let job = request.quint.as_ref()?;
    let mut args = vec![
        "verify".into(),
        root.join("model").join(&job.model).display().to_string(),
        "--emit-dir".into(),
        root.join("state/emit").display().to_string(),
        "--main".into(),
        job.module.clone(),
        "--init".into(),
        job.init.clone(),
        "--step".into(),
        job.step.clone(),
    ];
    if !job.invariants.is_empty() {
        args.push("--invariants".into());
        args.extend(job.invariants.iter().cloned());
    }
    if let Some(temporal) = &job.temporal {
        args.extend(["--temporal".into(), temporal.clone()]);
    }
    if let Some(constraint) = &job.constraint {
        args.extend(["--constraint".into(), constraint.clone()]);
    }
    Some(("quint".into(), args))
}

/// TLC requires its original thread count and fingerprint function during recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    /// Original checker thread count (tlx may use the newly admitted count).
    pub cpus: u32,
    /// TLC fingerprint function printed in the original engine log.
    pub fingerprint: Option<u64>,
}

/// Construct an engine command with absolute input and scratch paths, following tlcq's exec.rs.
pub fn engine_command(
    request: &ExecRequest,
    root: &Path,
    libs: &[PathBuf],
) -> (String, Vec<String>) {
    let model = if request.quint.is_some() {
        root.join("state/emit")
    } else {
        root.join("model")
    };
    let module = model
        .join(format!("{}.tla", request.spec))
        .display()
        .to_string();
    let cfg = model
        .join(if request.quint.is_some() {
            format!("{}.cfg", request.spec)
        } else {
            "job.cfg".into()
        })
        .display()
        .to_string();
    let scratch = root.join("state/scratch").display().to_string();
    let cpus = if request.engine == Engine::Tlc {
        request.recovery.as_ref().map_or(request.cpus, |r| r.cpus)
    } else {
        request.cpus
    }
    .to_string();
    let mut args = match request.engine {
        Engine::Tlx => vec![
            "check".into(),
            module.clone(),
            "-config".into(),
            cfg.clone(),
            "-workers".into(),
            cpus.clone(),
            "-maxmem".into(),
            format!("{}M", request.memory_mib),
        ],
        Engine::Tlc => {
            // Leave room for the JVM and off-heap structures beneath the hard container limit.
            let mut args = vec![
                format!("-Xmx{}m", request.memory_mib * 70 / 100),
                "-XX:+UseParallelGC".into(),
            ];
            if !libs.is_empty() {
                args.push(format!(
                    "-DTLA-Library={}",
                    libs.iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join(":")
                ));
            }
            args.extend([
                "-cp".into(),
                "/opt/wrq/jars/*".into(),
                "tlc2.TLC".into(),
                "-workers".into(),
                cpus,
                "-noGenerateSpecTE".into(),
            ]);
            args
        }
    };
    args.extend(["-metadir".into(), scratch]);
    if request.simulate.is_none() {
        args.extend([
            "-checkpoint".into(),
            (checkpoint_interval(Duration::from_secs(request.cap_secs)).as_secs() / 60).to_string(),
        ]);
    }
    if request.engine == Engine::Tlx {
        args.push("-progress".into());
        if !request.autosymmetry {
            args.push("-noautosymmetry".into());
        }
        for lib in libs {
            args.extend(["-I".into(), lib.display().to_string()]);
        }
    } else {
        append_tlc_typed_args(request, &mut args);
    }
    if let Some(recovery) = &request.recovery {
        args.extend([
            "-recover".into(),
            root.join("state/recover").display().to_string(),
        ]);
        if let Some(fp) = recovery
            .fingerprint
            .filter(|_| request.engine == Engine::Tlc)
        {
            args.extend(["-fp".into(), fp.to_string()]);
        }
    }
    args.extend(request.options.iter().cloned());
    if request.engine == Engine::Tlc {
        args.extend(["-config".into(), cfg, module]);
    }
    (
        if request.engine == Engine::Tlx {
            "tlx"
        } else {
            "java"
        }
        .into(),
        args,
    )
}

pub(super) fn append_tlc_typed_args(request: &ExecRequest, args: &mut Vec<String>) {
    if let Some(sim) = request.simulate {
        args.push("-simulate".into());
        if let Some(num) = sim.num {
            args.push(format!("num={num}"));
        }
        if let Some(depth) = sim.depth {
            args.extend(["-depth".into(), depth.to_string()]);
        }
        if let Some(seed) = sim.seed {
            args.extend(["-seed".into(), seed.to_string()]);
        }
    }
    if request.continue_on_error {
        args.push("-continue".into());
    }
    if let Some(minutes) = request.coverage {
        args.extend(["-coverage".into(), minutes.to_string()]);
    }
}
