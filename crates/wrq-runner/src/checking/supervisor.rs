//! In-container engine execution. The runner owns the container; this process records engine facts.
use crate::supervisor_snapshot::{AsyncSnapshots, Snapshot, POINTER};
use crate::{tla_result::summarize, TlaFacts};
use serde::{Deserialize, Serialize};
use std::{
    fmt::Write as _,
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};
use wrq_core::Engine;

/// The longest checkpoint interval: a big state space is slowed by each checkpoint it writes.
const MAX_CHECKPOINT_MINUTES: u64 = 10;

/// The interval at which the engine checkpoints: a fifth of the running time cap, in whole
/// minutes, at least one and at most ten, so that every job has several checkpoints before its
/// cap. The verdict does not depend on it.
pub(crate) fn checkpoint_interval(cap_secs: u64) -> Duration {
    // A fifth of the cap in minutes is `cap_secs / 300`; add half a minute's worth to round.
    let minutes = (cap_secs.saturating_add(150) / 300).clamp(1, MAX_CHECKPOINT_MINUTES);
    Duration::from_mins(minutes)
}

/// How long after the cap a checkpoint is awaited: one interval, plus one minute to write its files.
pub(crate) fn checkpoint_grace(cap_secs: u64) -> Duration {
    checkpoint_interval(cap_secs) + Duration::from_mins(1)
}

/// How often the supervisor records resources through a long level; tlx's `-progress` prints at
/// the same interval, so its level times are known to about this.
pub(crate) const HEARTBEAT: Duration = Duration::from_secs(10);

#[cfg(test)]
thread_local! {
    /// A shorter heartbeat for one test's thread, so a test of the heartbeat does not wait out ten
    /// seconds of the clock.
    pub(crate) static SHORT_HEARTBEAT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The heartbeat interval in force. The environment override exists for subprocess tests.
pub(crate) fn heartbeat_interval() -> Duration {
    #[cfg(test)]
    if let Some(shorter) = SHORT_HEARTBEAT.get() {
        return shorter;
    }
    std::env::var("WRQ_HEARTBEAT_INTERVAL_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(HEARTBEAT, Duration::from_millis)
}

/// Where the container's cgroup is mounted, overridable when the supervisor runs as a test process.
fn container_cgroup() -> PathBuf {
    std::env::var_os("WRQ_SUPERVISOR_CGROUP_DIR")
        .map_or_else(|| PathBuf::from("/sys/fs/cgroup"), PathBuf::from)
}

/// The interval at which an engine prints progress, which is how coarse a level time is. TLC
/// prints once a minute and has no flag for more.
pub(crate) fn progress_resolution_ms(engine: Engine) -> u64 {
    if engine == Engine::Tlx {
        u64::try_from(HEARTBEAT.as_millis()).unwrap_or(u64::MAX)
    } else {
        60_000
    }
}

/// A byte count in GiB with one decimal, as the disk cap and the size reached are told.
fn gib(bytes: u64) -> String {
    let tenths = bytes / (1024 * 1024 * 1024 / 10);
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

/// The reason of a stop at the disk cap, which names the cap and the size reached.
fn disk_cap_text(cap: u64, reached: u64) -> String {
    format!(
        "{}{} ({} reached)",
        crate::pause::DISK_CAP_STOP,
        gib(cap),
        gib(reached)
    )
}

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

const fn autosymmetry_default() -> bool {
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

/// Generic supervisor envelope; absence after a memory kill is expected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecFacts {
    /// Streaming output was blocked or failed; the full engine log remains on disk.
    #[serde(default)]
    pub output_truncated: bool,
    /// Engine exit code, absent when killed by a signal.
    pub exit_status: Option<i32>,
    /// Unix signal that ended the engine.
    pub signal: Option<i32>,
    /// Running time spent inside the supervisor.
    pub elapsed_ms: u64,
    /// The supervisor stopped the engine at its time cap.
    pub cap_exhausted: bool,
    /// Cap stop reason, including the retained checkpoint and its observed age.
    #[serde(default)]
    pub cap_reason: Option<String>,
    /// Which came first, the owner's pause request or the cap; absent in facts written before the
    /// kind was recorded, which read it from the reason's text.
    #[serde(default)]
    pub pause_kind: Option<crate::PauseKind>,
    /// True when a TLC simulation run stopped cleanly at its time cap (not a checkpoint pause).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub simulate_capped: bool,
    /// Facts understood by the TLA kind.
    pub tla: TlaFacts,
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
            (checkpoint_interval(request.cap_secs).as_secs() / 60).to_string(),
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

fn append_tlc_typed_args(request: &ExecRequest, args: &mut Vec<String>) {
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

/// Run the packaged job in `root`, refusing a checker installation with a different identity.
/// The result is saved before returning; the supervisor itself exits successfully after recording
/// any engine exit, leaving expected-result settlement to the runner.
pub fn exec(root: &Path, engines: &Path) -> std::io::Result<()> {
    exec_inner(root, engines, crate::supervisor_tlc_snapshot::INTERVAL)
}

/// Run the supervisor with a specified TLC publication interval, for test fixtures.
#[cfg(feature = "test-fixture")]
pub fn exec_with_tlc_interval(
    root: &Path,
    engines: &Path,
    tlc_interval: Duration,
) -> std::io::Result<()> {
    exec_inner(root, engines, tlc_interval)
}

fn exec_inner(root: &Path, engines: &Path, tlc_interval: Duration) -> std::io::Result<()> {
    let request: ExecRequest = serde_json::from_slice(&fs::read(root.join("exec.json"))?)?;
    let mut version = match request.engine {
        Engine::Tlx => format!(
            "tlx {}",
            fs::read_to_string(engines.join("tlx.rev"))?.trim()
        ),
        Engine::Tlc => format!("tlc {}", wrq_core::jar_version(&engines.join("jars"))?),
    };
    if request.quint.is_some() {
        if request.engine == Engine::Tlc {
            let _written = write!(
                version,
                "; tlx {}",
                fs::read_to_string(engines.join("tlx.rev"))?.trim()
            );
        }
        let _written = write!(
            version,
            "; quint {}; apalache {}",
            fs::read_to_string(engines.join("quint.rev"))?.trim(),
            fs::read_to_string(engines.join("apalache.version"))?.trim()
        );
    }
    if version != request.identity {
        return Err(std::io::Error::other(
            "installed checker identity differs from submitted content id",
        ));
    }
    let mut libs: Vec<_> = fs::read_dir(root.join("lib"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let index = entry.file_name().to_str()?.parse::<usize>().ok()?;
            Some((index, entry.path()))
        })
        .collect();
    libs.sort_by_key(|(index, _)| *index);
    let mut libs: Vec<_> = libs.into_iter().map(|(_, path)| path).collect();
    let started = Instant::now();
    let mut preparation_truncated = false;
    if let Some((program, args)) = quint_command(&request, root) {
        let emitted = root.join("state/emit");
        if needs_preparation(&emitted, &request.spec) {
            if emitted.exists() {
                fs::remove_dir_all(&emitted)?;
            }
            fs::create_dir_all(root.join("state"))?;
            let mut series = open_series(&request, &root.join("state"))?;
            let log = fs::File::create(root.join("state/prepare.log"))?;
            let mut child = Command::new(engines.join(program))
                .args(args)
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()?;
            let forwarding = crate::supervisor_output::Forwarder::start(fs::File::open(
                root.join("state/prepare.log"),
            )?)?;
            let (status, capped) =
                wait_recording(&mut child, &mut series, &request, root, started)?;
            preparation_truncated = forwarding.finish();
            if capped {
                let state = root.join("state");
                fs::create_dir_all(state.join("scratch"))?;
                fs::File::create(state.join("engine.log"))?;
                return write_facts(
                    &state,
                    status,
                    started.elapsed(),
                    Some((
                        crate::PauseKind::Cap,
                        format!(
                            "at its {}s cap; no complete checkpoint was retained",
                            request.cap_secs
                        ),
                    )),
                    preparation_truncated,
                    None,
                    false,
                );
            }
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "Quint preparation failed: {status}"
                )));
            }
            let cfg = emitted.join(format!("{}.cfg", request.spec));
            fs::write(
                &cfg,
                crate::quint_cfg::named_invariants_only(&fs::read_to_string(&cfg)?),
            )?;
        }
        libs.push(emitted);
    }
    let (program, mut args) = engine_command(&request, root, &libs);
    let mut command = if request.engine == Engine::Tlx {
        Command::new(engines.join(program))
    } else {
        let classpath = engines.join("jars/*").display().to_string();
        for arg in &mut args {
            if arg == "/opt/wrq/jars/*" {
                arg.clone_from(&classpath);
            }
        }
        Command::new(program)
    };
    command.args(args);
    command.envs(&request.env);
    supervise_started(
        &request,
        root,
        &mut command,
        started,
        preparation_truncated,
        checkpoint_grace(request.cap_secs),
        tlc_interval,
    )
}

fn needs_preparation(emitted: &Path, spec: &str) -> bool {
    !emitted.join(format!("{spec}.cfg")).is_file() || !emitted.join(format!("{spec}.tla")).is_file()
}

/// The attempt's records, continuing those of the attempts before it.
fn open_series(request: &ExecRequest, state: &Path) -> std::io::Result<crate::series::Series> {
    let mut series =
        crate::series::Series::open(&state.join("series"), 1000).map_err(std::io::Error::other)?;
    series.seed(&request.prior_levels);
    Ok(series)
}

/// Wait for Quint's preparation, recording a heartbeat row every [`heartbeat_interval`] as the engine's
/// supervision does, so a job that is still compiling shows rows and running time like a TLA job.
fn wait_recording(
    child: &mut std::process::Child,
    series: &mut crate::series::Series,
    request: &ExecRequest,
    root: &Path,
    started: Instant,
) -> std::io::Result<(ExitStatus, bool)> {
    let state = root.join("state");
    let resolution = progress_resolution_ms(request.engine);
    let cgroup = container_cgroup();
    let mut beat = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, false));
        }
        if Duration::from_millis(request.prior_running_ms).saturating_add(started.elapsed())
            >= Duration::from_secs(request.cap_secs)
        {
            child.kill()?;
            return Ok((child.wait()?, true));
        }
        if beat.elapsed() >= heartbeat_interval() {
            let sample =
                crate::series::resources(&cgroup, &state, &state.join("scratch"), child.id());
            let reached = sample.disk_bytes;
            series.set_resources(sample);
            if let Some(cap) = request.disk_cap_bytes.filter(|cap| reached >= *cap) {
                let _killed = child.kill();
                let _reaped = child.wait();
                return Err(std::io::Error::other(format!(
                    "Quint preparation stopped {}",
                    disk_cap_text(cap, reached)
                )));
            }
            let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            if let Err(error) =
                series.heartbeat(request.prior_running_ms.saturating_add(elapsed), resolution)
            {
                let _killed = child.kill();
                let _reaped = child.wait();
                return Err(error);
            }
            beat = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
pub(crate) fn supervise(
    request: &ExecRequest,
    root: &Path,
    command: &mut Command,
) -> std::io::Result<()> {
    supervise_with_grace(request, root, command, checkpoint_grace(request.cap_secs))
}

#[cfg(test)]
pub(crate) fn supervise_with_grace(
    request: &ExecRequest,
    root: &Path,
    command: &mut Command,
    grace: Duration,
) -> std::io::Result<()> {
    supervise_started(
        request,
        root,
        command,
        Instant::now(),
        false,
        grace,
        crate::supervisor_tlc_snapshot::INTERVAL,
    )
}

fn has_extra_files(model: &Path) -> bool {
    let Ok(entries) = fs::read_dir(model) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name != "job.cfg" && !name.ends_with(".tla")
    })
}

fn engine_work_dir(request: &ExecRequest, root: &Path) -> PathBuf {
    let model = root.join("model");
    if request.quint.is_none() && has_extra_files(&model) {
        model
    } else {
        root.to_path_buf()
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the supervision loop coordinates progress sampling, checkpoint observation and child cleanup"
)]
pub(crate) fn supervise_started(
    request: &ExecRequest,
    root: &Path,
    command: &mut Command,
    start: Instant,
    preparation_truncated: bool,
    grace: Duration,
    tlc_interval: Duration,
) -> std::io::Result<()> {
    let state = root.join("state");
    fs::create_dir_all(state.join("scratch"))?;
    let mut snapshots = if request.engine == Engine::Tlx {
        Some(AsyncSnapshots::start(&state, request.recovery.is_some())?)
    } else {
        None
    };
    let mut tlc_snapshots = if request.engine == Engine::Tlc && request.simulate.is_none() {
        Some(
            crate::supervisor_tlc_snapshot::TlcSnapshots::start_with_interval(
                &state,
                tlc_interval,
            )?,
        )
    } else {
        None
    };
    let log = fs::File::create(state.join("engine.log"))?;
    let mut tail = BufReader::new(fs::File::open(state.join("engine.log"))?);
    let mut pending = String::new();
    let mut series = open_series(request, &state)?;
    let mut child = command
        .current_dir(engine_work_dir(request, root))
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()?;
    let forwarding = match fs::File::open(state.join("engine.log"))
        .and_then(crate::supervisor_output::Forwarder::start)
    {
        Ok(forwarding) => forwarding,
        Err(error) => {
            let _killed = child.kill();
            let _reaped = child.wait();
            return Err(error);
        }
    };
    let cgroup = &container_cgroup();
    let resolution = progress_resolution_ms(request.engine);
    let mut sample = crate::series::resources(cgroup, &state, &state.join("scratch"), child.id());
    series.set_resources(sample.clone());
    let mut exhausted = false;
    let mut cap_reached = None;
    let mut stopped_by = None;
    let mut disk_stop = None;
    let result = (|| -> std::io::Result<ExitStatus> {
        if request.recovery.is_some() {
            series
                .resume(request.prior_running_ms, resolution)
                .map_err(std::io::Error::other)?;
        }
        let mut heartbeat = Instant::now();
        let status = loop {
            let finished = child.try_wait()?;
            let log_checkpointed = checkpoint_completed(&mut tail, &mut pending, &mut |line| {
                if let Some(counts) = crate::tla_result::progress_counts(line) {
                    let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    crate::series::memory(&mut sample, cgroup, child.id());
                    series.set_resources(sample.clone());
                    series
                        .level(
                            counts,
                            request.prior_running_ms.saturating_add(elapsed),
                            resolution,
                        )
                        .map_err(std::io::Error::other)?;
                } else if request.engine == Engine::Tlx {
                    if let Some(bytes) = crate::series::accounted(line) {
                        sample.engine_accounted = Some(bytes);
                        series.set_resources(sample.clone());
                        let elapsed =
                            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                        series
                            .engine_memory(
                                request.prior_running_ms.saturating_add(elapsed),
                                resolution,
                            )
                            .map_err(std::io::Error::other)?;
                    }
                }
                Ok(())
            })?;
            if let Some(snapshots) = &mut tlc_snapshots {
                if let Some(offset) = log_checkpointed {
                    snapshots.completed(&state, offset)?;
                }
                snapshots.poll(&state, start.elapsed(), false);
            }
            let checkpointed = if let Some(snapshots) = &mut snapshots {
                snapshots.observe(&state, start.elapsed())?
            } else {
                log_checkpointed.is_some() && checkpoint(&state)?.is_some()
            };
            if heartbeat.elapsed() >= heartbeat_interval() {
                sample =
                    crate::series::resources(cgroup, &state, &state.join("scratch"), child.id());
                series.set_resources(sample.clone());
                let elapsed = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                series
                    .heartbeat(request.prior_running_ms.saturating_add(elapsed), resolution)
                    .map_err(std::io::Error::other)?;
                heartbeat = Instant::now();
            }
            if let Some(status) = finished {
                break status;
            }
            // The disk cap stops the engine at once: waiting for a checkpoint would write more.
            if let Some(cap) = request
                .disk_cap_bytes
                .filter(|cap| sample.disk_bytes >= *cap)
            {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                exhausted = true;
                stopped_by = Some(crate::PauseKind::Cap);
                disk_stop = Some(disk_cap_text(cap, sample.disk_bytes));
                child.kill()?;
                break child.wait()?;
            }
            let running =
                Duration::from_millis(request.prior_running_ms).saturating_add(start.elapsed());
            // An operator's pause request acts as a cap that is already reached.
            let pause = state.join(crate::controls::PAUSE_REQUEST).exists();
            let cap = if pause {
                Duration::ZERO
            } else {
                Duration::from_secs(request.cap_secs)
            };
            // The stop is named for whichever came first: the cap or the pause request.
            if stopped_by.is_none() {
                if running >= Duration::from_secs(request.cap_secs) {
                    stopped_by = Some(crate::PauseKind::Cap);
                } else if pause {
                    stopped_by = Some(crate::PauseKind::Requested);
                }
            }
            let grace_expired =
                running >= cap && cap_reached.get_or_insert_with(Instant::now).elapsed() >= grace;
            if running >= cap
                && (request.simulate.is_some()
                    || checkpointed
                    || (request.engine == Engine::Tlx && grace_expired))
            {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                exhausted = true;
                child.kill()?;
                break child.wait()?;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        Ok(status)
    })();
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let _killed = child.kill();
            let _reaped = child.wait();
            if let Some(snapshots) = &mut snapshots {
                let _finished = snapshots.finish(&state, start.elapsed());
            }
            if let Some(snapshots) = &mut tlc_snapshots {
                let _finished = snapshots.finish(&state, start.elapsed());
            }
            forwarding.finish();
            return Err(error);
        }
    };
    let elapsed = start.elapsed();
    let confirmed = if let Some(snapshots) = &mut snapshots {
        match snapshots.finish(&state, elapsed) {
            Ok(confirmed) => Some(confirmed),
            Err(error) => {
                forwarding.finish();
                return Err(error);
            }
        }
    } else if let Some(snapshots) = &mut tlc_snapshots {
        match snapshots.finish(&state, elapsed) {
            Ok(confirmed) => confirmed.map(Some),
            Err(error) => {
                forwarding.finish();
                return Err(error);
            }
        }
    } else {
        None
    };
    let reason = if exhausted {
        let kind = stopped_by.unwrap_or(crate::PauseKind::Cap);
        Some((
            kind,
            cap_reason(
                &state,
                request.cap_secs,
                elapsed,
                kind,
                disk_stop.as_deref(),
                confirmed.as_ref(),
            )?,
        ))
    } else {
        None
    };
    let simulate_time_cap = request.simulate.is_some()
        && disk_stop.is_none()
        && stopped_by == Some(crate::PauseKind::Cap);
    write_facts(
        &state,
        status,
        elapsed,
        reason,
        forwarding.finish() || preparation_truncated,
        confirmed.as_ref(),
        simulate_time_cap,
    )
}

fn cap_reason(
    state: &Path,
    cap_secs: u64,
    elapsed: Duration,
    kind: crate::PauseKind,
    disk_stop: Option<&str>,
    confirmed: Option<&Option<Snapshot>>,
) -> std::io::Result<String> {
    let checkpoint = if let Some(snapshot) = confirmed {
        snapshot.as_ref().map_or_else(
            || "no complete checkpoint was retained".into(),
            |snapshot| snapshot.reason(elapsed),
        )
    } else {
        checkpoint(state)?.map_or_else(
            || "no complete checkpoint was retained".into(),
            |path| format!("checkpoint {}", path.display()),
        )
    };
    Ok(if let Some(stop) = disk_stop {
        format!("{stop}; {checkpoint}")
    } else if kind == crate::PauseKind::Requested {
        format!("paused on request; {checkpoint}")
    } else {
        format!("at its {cap_secs}s cap; {checkpoint}")
    })
}

/// Publish final engine facts only after the engine has stopped; checkpoint files are left intact.
fn write_facts(
    state: &Path,
    status: ExitStatus,
    elapsed: Duration,
    cap: Option<(crate::PauseKind, String)>,
    output_truncated: bool,
    confirmed: Option<&Option<Snapshot>>,
    simulate: bool,
) -> std::io::Result<()> {
    let reader = fs::File::open(state.join("engine.log"))?;
    let length = reader.metadata()?.len();
    let mut text = String::new();
    reader.take(length).read_to_string(&mut text)?;
    let mut tla = summarize(&text);
    tla.checkpoint = if let Some(snapshot) = confirmed {
        snapshot.as_ref().map(Snapshot::directory)
    } else {
        checkpoint(state)?
    };
    let cap_exhausted = cap.is_some() && status.signal() == Some(9);
    let facts = ExecFacts {
        output_truncated,
        exit_status: status.code(),
        signal: status.signal(),
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        cap_exhausted,
        pause_kind: cap.as_ref().map(|(kind, _)| *kind),
        cap_reason: cap.map(|(_, reason)| reason),
        simulate_capped: simulate && cap_exhausted,
        tla,
    };
    let mut file = fs::File::create(state.join("facts.new"))?;
    file.write_all(&serde_json::to_vec(&facts)?)?;
    file.sync_all()?;
    fs::rename(state.join("facts.new"), state.join("facts.json"))?;
    fs::File::open(state)?.sync_all()
}

/// Read only the current log snapshot: a continuously appending engine must not prevent the
/// supervisor returning to its timer and child status. Keep partial lines for the next poll.
fn checkpoint_completed(
    tail: &mut BufReader<fs::File>,
    pending: &mut String,
    line: &mut impl FnMut(&str) -> std::io::Result<()>,
) -> std::io::Result<Option<u64>> {
    let position = tail.stream_position()?;
    let available = tail.get_ref().metadata()?.len().saturating_sub(position);
    let mut batch = Read::by_ref(tail).take(available);
    let mut offset = position;
    let mut completed = None;
    loop {
        let read = batch.read_line(pending)?;
        if read == 0 {
            break;
        }
        offset += u64::try_from(read).map_err(std::io::Error::other)?;
        if pending.ends_with('\n') {
            line(pending)?;
            if pending.starts_with("Checkpointing of run") {
                completed = None;
            } else if pending.starts_with("Checkpointing completed") {
                completed = Some(offset);
            }
            pending.clear();
        }
    }
    Ok(completed)
}

pub(crate) fn checkpoint(state: &Path) -> std::io::Result<Option<PathBuf>> {
    if state.join("tlc-snapshot.json").try_exists()? {
        return Ok(crate::supervisor_tlc_snapshot::read_snapshot(state)?
            .map(|snapshot| snapshot.directory()));
    }
    if state.join(POINTER).try_exists()? {
        return Ok(Snapshot::read(state)?.map(|snapshot| snapshot.directory()));
    }
    let scratch = state.join("scratch");
    if scratch.join("checkpoint/MANIFEST").is_file() {
        return Ok(Some("scratch".into()));
    }
    for entry in fs::read_dir(scratch)? {
        let entry = entry?;
        if entry.path().join("queue.chkpt").is_file() {
            return Ok(Some(PathBuf::from("scratch").join(entry.file_name())));
        }
    }
    let recovery = state.join("recover");
    if recovery.join("checkpoint/MANIFEST").is_file() || recovery.join("queue.chkpt").is_file() {
        return Ok(Some("recover".into()));
    }
    Ok(None)
}
