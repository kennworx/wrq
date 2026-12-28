//! Job, scope and TLA command-line arguments.
//! Clap derives keep flag parsing and validation beside the owning argument types.

use super::ManagerArgs;
use clap::Subcommand;
use std::path::PathBuf;

/// Explicit TLA recovery; every recovery starts a new attempt on the checkpoint's host.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum TlaCommand {
    /// Put a paused or OOM TLA/Quint job first in the queue and recover its checkpoint.
    #[command(
        after_help = "Run `wrq tla sizes` to see the server's configured small/medium/big limits.\n\n\
                      Passing --size applies that size's CPUs, memory, and time cap unless\n\
                      overridden by --timeout or --memory. A TLC checkpoint keeps its original\n\
                      CPU count.\n\n\
                      Only paused or OOM jobs with a kept checkpoint can be resumed; a running or\n\
                      queued job cannot be resumed or have its cap changed in flight (pause or\n\
                      cancel it first). Run from the owning worktree unless using --manager-credential."
    )]
    Resume {
        /// Job content id.
        id: String,
        /// New size (small, medium, big); applies the server's CPUs, memory, and time cap.
        #[arg(long, value_parser = parse_size)]
        size: Option<wrq_core::Size>,
        /// Override the running time cap, such as 30m or 2h.
        #[arg(long)]
        timeout: Option<wrq_core::Timeout>,
        /// Override the hard memory limit, such as 48g.
        #[arg(long)]
        memory: Option<wrq_core::Memory>,
        #[command(flatten)]
        manager: ManagerArgs,
    },
    /// Show the server's configured TLA/Quint size limits (small, medium, big).
    Sizes {
        /// Output JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Stop a running TLA job at its next checkpoint; `resume` continues it.
    Pause {
        /// Job content id.
        id: String,
        #[command(flatten)]
        manager: ManagerArgs,
    },
    /// Pause a running TLA job's containers: its CPUs are free at once, its memory is kept.
    Freeze {
        /// Job content id.
        id: String,
    },
    /// Run a frozen job again, as soon as its CPUs are free.
    Unfreeze {
        /// Job content id.
        id: String,
    },
    /// Keep a queued TLA job queued, skipped by admission, until it is released.
    Hold {
        /// Job content id.
        id: String,
        /// Why it is held; `status` shows it.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Let a held job be admitted again.
    Release {
        /// Job content id.
        id: String,
    },
    /// List the earlier runs of a job's configuration, newest first, each flagged comparable or
    /// not with the reference (the newest run unless `--spec` or `--config` gives one).
    Runs(RunsArgs),
    /// Print one run's level series as JSON.
    Series {
        /// The run id from `runs`.
        run: String,
    },
    /// Extract and display a counterexample trace from a TLA+ job's retained log.
    Trace {
        /// Job content id.
        id: String,
        /// Emit the parsed trace as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Submit a standalone `<Spec.tla>` + `<Cfg.cfg>` check without writing a `.wrq.toml`.
    Check(TlaCheckArgs),
}

/// Standalone TLA+ check arguments (`wrq tla check <Spec.tla> <Cfg.cfg>`).
#[derive(Debug, PartialEq, Eq, clap::Args)]
#[expect(clippy::struct_excessive_bools, reason = "CLI flags")]
pub struct TlaCheckArgs {
    /// Path to the main `<Spec.tla>` module.
    pub spec: PathBuf,
    /// Path to the `<Cfg.cfg>` configuration file.
    pub cfg: PathBuf,
    /// Checker engine (`tlx` or `tlc`).
    #[arg(long, value_parser = parse_engine)]
    pub engine: Option<wrq_core::Engine>,
    /// Initial TLA size (`small`, `medium`, or `big`).
    #[arg(long, value_parser = parse_size)]
    pub size: Option<wrq_core::Size>,
    /// Running time cap, such as `30m` or `2h`.
    #[arg(long)]
    pub timeout: Option<wrq_core::Timeout>,
    /// Extra files relative to the spec directory to bundle (repeatable).
    #[arg(long = "extra-file")]
    pub extra_files: Vec<PathBuf>,
    /// Environment variables passed to the checker (`KEY=VAL`, repeatable).
    #[arg(long = "env", value_name = "KEY=VAL")]
    pub env: Vec<String>,
    /// Bypass cached ended results and start a fresh attempt.
    #[arg(long)]
    pub no_cache: bool,
    /// Wait for the check to finish after submitting (prints verdict/logs).
    #[arg(long)]
    pub wait: bool,
    /// Wait and print a compact structured summary instead of raw logs.
    #[arg(long)]
    pub summary: bool,
    /// Emit `--summary` output as JSON.
    #[arg(long, requires = "summary")]
    pub json: bool,
}

/// Which runs of one job and configuration `wrq tla runs` lists.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct RunsArgs {
    /// Job name in the job file.
    pub name: String,
    /// The configuration, as the job file names it.
    #[arg(long)]
    pub configuration: String,
    /// The project; by default the one the current directory belongs to.
    #[arg(long)]
    pub project: Option<String>,
    /// Keep runs with this outcome, such as passed, unexpected, timeout, paused or `at_cap`.
    #[arg(long)]
    pub outcome: Option<String>,
    /// Keep complete runs (true) or partial ones (false).
    #[arg(long)]
    pub complete: Option<bool>,
    /// Keep runs of this engine, such as tlx or tlc.
    #[arg(long)]
    pub engine: Option<String>,
    /// The reference spec hash runs are compared with.
    #[arg(long)]
    pub spec: Option<String>,
    /// The reference configuration hash runs are compared with.
    #[arg(long)]
    pub config: Option<String>,
    /// Keep runs comparable with the reference (true) or those that are not (false).
    #[arg(long)]
    pub comparable: Option<bool>,
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
}

/// Named job selection; command arguments after -- are appended verbatim.
#[derive(Debug, PartialEq, Eq, clap::Args)]
#[expect(clippy::struct_excessive_bools, reason = "CLI flags")]
pub struct JobArgs {
    /// Job name in the job file.
    #[arg(required_unless_present = "from")]
    pub name: Option<String>,
    /// Start a smaller check from saved inputs of a failed resume or ended check (submit only).
    #[arg(long, value_name = "JOB_ID", requires = "size", conflicts_with_all = ["name", "file", "config", "args", "json", "sidecars", "expect_source_sha256"])]
    pub from: Option<String>,
    /// Explicit job file, instead of searching parents.
    #[arg(short = 'f')]
    pub file: Option<PathBuf>,
    /// Initial TLA size, overriding the job file declaration.
    #[arg(long, value_parser = parse_size)]
    pub size: Option<wrq_core::Size>,
    /// Select TLA configurations, repeatable: declared name or repository-relative path.
    /// Leading ./ and absolute paths inside the worktree are accepted. Without this flag all
    /// configurations are submitted. TLA jobs only; unknown configurations fail before any
    /// request with the declared list (exit 2).
    #[arg(long)]
    pub config: Vec<String>,
    /// Print submitted configuration names, paths and IDs as JSON (submit only).
    #[arg(long)]
    pub json: bool,
    /// With `wrq run`, also print the lines of the job's sidecars, which are left out by default.
    #[arg(long)]
    pub sidecars: bool,
    /// Mark this job as critical to run ASAP, bypassing numeric priority, non-critical
    /// reservations, and skip-ahead (checked against coordinator policy on arrival).
    #[arg(long)]
    pub critical: bool,
    /// Bypass cached ended results and start a fresh attempt.
    #[arg(long)]
    pub no_cache: bool,
    /// Fail closed unless the packaged container source tree matches this SHA-256 digest
    /// (`sha256:<64-hex>` or `<64-hex>`), checked both before upload and on the coordinator.
    #[arg(long, value_name = "SHA256")]
    pub expect_source_sha256: Option<String>,
    /// Arguments appended to the job command.
    #[arg(last = true)]
    pub args: Vec<String>,
}

/// Options for `wrq source-digest`.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct SourceDigestArgs {
    /// Directory inside the Git worktree (defaults to the current working directory).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Print JSON `{source_tree_sha256, archive_sha256, file_count}`.
    #[arg(long)]
    pub json: bool,
}

fn parse_engine(text: &str) -> Result<wrq_core::Engine, String> {
    match text {
        "tlx" => Ok(wrq_core::Engine::Tlx),
        "tlc" => Ok(wrq_core::Engine::Tlc),
        _ => Err("expected tlx or tlc".into()),
    }
}

fn parse_size(text: &str) -> Result<wrq_core::Size, String> {
    wrq_core::Size::ALL
        .into_iter()
        .find(|size| size.name() == text)
        .ok_or_else(|| "size must be small, medium or big".into())
}

/// What `status` takes: the scope and format of the job list, or `--runner`.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct StatusArgs {
    /// Show only this job and the waits between its attempts.
    #[arg(conflicts_with = "runner")]
    pub id: Option<String>,
    #[command(flatten)]
    pub scope: Scope,
    /// Show the runner's own memory and CPU use instead of the jobs.
    #[arg(long)]
    pub runner: bool,
}

/// Source scope and output format.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct Scope {
    /// Include all worktrees.
    #[arg(long)]
    pub all: bool,
    /// Print JSON records.
    #[arg(long)]
    pub json: bool,
}

/// `wrq ls`: the scope, and the two lists of stopped jobs the owner can ask for.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct LsArgs {
    /// Source scope and output format.
    #[command(flatten)]
    pub scope: Scope,
    /// Only jobs that wait paused for their owner, including cap stops in text output.
    /// With --json, add --at-cap to also list cap stops.
    #[arg(long)]
    pub paused: bool,
    /// Only the jobs that stopped at their size's time cap: a size violation that waits for a
    /// decision (a longer cap, a bigger size, a bounded model, or cancel).
    #[arg(long)]
    pub at_cap: bool,
    /// Maximum jobs per page (at most 200).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub limit: Option<u64>,
    /// Continue after this job id.
    #[arg(long)]
    pub before: Option<String>,
    /// Follow every page instead of listing just one.
    #[arg(long)]
    pub all_pages: bool,
}
