//! The command line: what `wrq` parses and what each command does.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Exit code for a wrq fault (`DESIGN.md`, section 6).
const EXIT_WRQ_ERROR: u8 = 70;

/// wrq: one queue for TLA+, Quint and container jobs.
#[derive(Debug, Parser)]
#[command(
    name = "wrq",
    version,
    about,
    after_help = "HTTP run/wait: queued status at start and every 10s (WRQ_PROGRESS_SECS overrides); running prints new logs only. Polls sleep 1s, 5s, then 10s with inactivity; queued-to-running and output reset the pace.\n\nExit codes:\n  0: passed\n  1: property/check violation, unexpected verdict, or failed command\n  2: configuration selection or unsupported-engine option\n  64: CLI usage or invalid job file\n  65: TLA+ configuration or specification parse/semantic error (uncached)\n  69: coordinator unavailable after retries\n  70: wrq internal or I/O error\n  75: paused at checkpoint or running-time cap (resumable)\n  124: timeout reached\n  130: cancelled\n  137: out of memory (OOM)\nContainer job exit codes pass through unchanged."
)]
struct Cli {
    /// The Docker context that reaches the runner; beats `WRQ_CONTEXT` and the config file.
    #[arg(long, global = true)]
    context: Option<String>,
    /// What to do.
    #[command(subcommand)]
    command: Command,
}

/// Image build and retention operations.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ImagesCommand {
    /// Discover and stop shared image builds over Docker exec.
    Build {
        /// Explicit coordinator Docker context and container: CONTEXT/CONTAINER.
        #[arg(long)]
        target: String,
        /// Runner host (required in a pool with several hosts).
        #[arg(long)]
        host: Option<String>,
        /// Build operation.
        #[command(subcommand)]
        command: ImageBuildCommand,
    },
    /// Preview eligible job images on the local runner without removing anything.
    CleanJobImages {
        /// Apply the preview when --engine-quiescent is also supplied.
        #[arg(long)]
        yes: bool,
        /// Acknowledge one wrq runner per engine: no other runner has live claims or unresolved
        /// reservations, and no other runner or direct writer (deploy, tag or build) acts during apply.
        #[arg(long)]
        engine_quiescent: bool,
        /// Override the sweep age for ordinary job images and managed dangling images (e.g. 2h).
        #[arg(long, value_parser = wrq_core::parse_duration_secs)]
        min_age: Option<u64>,
    },
    /// Preview image retention or adopt eligible unlabelled images.
    Prune {
        /// Select the host for this image operation.
        #[arg(long)]
        host: Option<String>,
        /// Preview only.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
        /// Confirm unlabelled adoption; applying base image retention is not available yet.
        #[arg(long)]
        yes: bool,
        /// Select unlabelled wrq-looking images for adoption.
        #[arg(long)]
        adopt_unlabelled: bool,
        /// Select old versions of declared base images for pruning.
        #[arg(long, conflicts_with_all = ["adopt_unlabelled", "min_age", "dangling", "preview_file", "from_preview"])]
        base_images: bool,
        /// Minimum image age for unlabelled adoption, for example 24h.
        #[arg(long, default_value = "24h", value_parser = wrq_core::parse_duration_secs)]
        min_age: u64,
        /// Include Docker-reported dangling images.
        #[arg(long, requires = "adopt_unlabelled")]
        dangling: bool,
        /// Write a new approval file from the dry run.
        #[arg(long, requires = "adopt_unlabelled", conflicts_with_all = ["yes", "from_preview"])]
        preview_file: Option<PathBuf>,
        /// Approve the identities from this preview file.
        #[arg(long, requires_all = ["adopt_unlabelled", "yes"])]
        from_preview: Option<PathBuf>,
        /// Clear an ambiguous prune request after verifying that the engine stopped deleting.
        #[arg(long, requires = "host", conflicts_with_all = ["yes", "dry_run", "base_images", "adopt_unlabelled"])]
        clear_fence: Option<String>,
        /// Clear one held pool-* or build-work-* reservation after verifying engine quiescence.
        #[arg(long, requires = "host", conflicts_with_all = ["clear_fence", "yes", "dry_run", "base_images", "adopt_unlabelled", "min_age"])]
        clear_intake: Option<String>,
    },
}

/// Operator controls for shared image builds.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ImageBuildCommand {
    /// List active build keys and idle times on the selected runner.
    Status,
    /// Stop a build only with verified containment and terminal engine rejection.
    Stop {
        /// Full key from build status on the same target and host.
        key: String,
    },
}

/// The agents' commands and the coordinator's container entry points.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// TLA checkpoint controls.
    Tla {
        /// TLA operation.
        #[command(subcommand)]
        command: TlaCommand,
    },
    /// Supervise one packaged TLA attempt inside its container.
    Exec {
        /// Absolute packaged-job directory.
        directory: PathBuf,
        /// Installed checker binaries and identities.
        #[arg(long, default_value = "/opt/wrq")]
        engines: PathBuf,
    },
    /// Inspect the coordinator's mgr identity.
    Mgr {
        /// Mgr operation.
        #[command(subcommand)]
        command: MgrCommand,
    },
    /// Serve the global queue using runners in a pool configuration.
    /// Run the manager (global queue, placement, forge pollers, and HTTP/UI server).
    #[command(name = "manager", alias = "coordinate")]
    Coordinate {
        /// Optional mgr/pool TOML for static hosts/elastic/peers (omit for dynamic QUIC runner self-registration).
        #[arg(long, alias = "config")]
        pool: Option<PathBuf>,
        /// Compressed input archive cap in bytes.
        #[arg(long, default_value_t = 67_108_864)]
        archive_cap: u64,
        /// Optional UDP address to accept outbound `noq` QUIC runner connections on (or `WRQ_LISTEN_RUNNERS`).
        #[arg(long)]
        listen_runners: Option<std::net::SocketAddr>,
        /// Path to a Podman secret file containing the shared QUIC runner auth token (e.g. `/run/secrets/wrq-runner-token`; or `WRQ_RUNNER_QUIC_TOKEN_FILE`).
        #[arg(long)]
        auth_token_file: Option<PathBuf>,
        /// OpenBao KV v2 secret reference (`<mount>/<path>[#<field>]`, e.g. `secret/wrq/runner#token`; or `WRQ_RUNNER_QUIC_TOKEN_OPENBAO`).
        #[arg(long)]
        auth_token_openbao: Option<String>,
        /// Inline shared secret token for local dev/testing (prefer `--auth-token-file` or `--auth-token-openbao`).
        #[arg(long)]
        auth_token: Option<String>,
    },
    /// Prepare separate coordinator and runner states from an offline combined snapshot.
    SplitState {
        /// Read-only offline snapshot, including any SQLite sidecars.
        source: PathBuf,
        /// New directory for the two state trees.
        output: PathBuf,
        /// Pool TOML to use on the new coordinator.
        #[arg(long)]
        pool: PathBuf,
        /// Existing runner host label, as named in the pool.
        #[arg(long)]
        host: String,
    },
    /// Run one host's local execution service without a coordinator.
    Runner {
        /// Host config TOML.
        #[arg(long)]
        config: PathBuf,
        /// Host label identifying this runner (or `WRQ_HOST`).
        #[arg(long)]
        host: Option<String>,
        /// Maximum container timeout in seconds.
        #[arg(long, default_value_t = 3600)]
        timeout_cap: u64,
        /// Compressed input archive cap in bytes.
        #[arg(long, default_value_t = 67_108_864)]
        archive_cap: u64,
        /// Optional manager QUIC UDP address for managed multi-machine mode (or `WRQ_MANAGER_ADDR`).
        #[arg(long, conflicts_with = "manager_iroh")]
        manager: Option<std::net::SocketAddr>,
        /// Optional manager iroh endpoint ID for NAT-traversing remote/cloud mode (or `WRQ_MANAGER_IROH`).
        #[arg(long, conflicts_with = "manager")]
        manager_iroh: Option<String>,
        /// Path to the mode-0600 runner iroh identity key file (created if missing; or `WRQ_IROH_KEY_FILE`).
        #[arg(long)]
        iroh_key_file: Option<PathBuf>,
        /// Relay selection for iroh (`default`, `disabled`, or self-hosted relay URL; or `WRQ_IROH_RELAY`).
        #[arg(long)]
        iroh_relay: Option<String>,
        /// Optional path to a cloud enrollment credential file (e.g. GCE instance identity JWT; or `WRQ_ENROLLMENT_CREDENTIAL_FILE`).
        #[arg(long)]
        enrollment_credential_file: Option<PathBuf>,
        /// Path to a Podman secret file containing the shared QUIC manager auth token (e.g. `/run/secrets/wrq-runner-token`; or `WRQ_RUNNER_QUIC_TOKEN_FILE`).
        #[arg(long)]
        auth_token_file: Option<PathBuf>,
        /// OpenBao KV v2 secret reference (`<mount>/<path>[#<field>]`, e.g. `secret/wrq/runner#token`; or `WRQ_RUNNER_QUIC_TOKEN_OPENBAO`).
        #[arg(long)]
        auth_token_openbao: Option<String>,
        /// Inline shared secret token for local dev/testing (prefer `--auth-token-file` or `--auth-token-openbao`).
        #[arg(long)]
        auth_token: Option<String>,
        /// Optional hex-encoded SHA-256 fingerprint of the manager's TLS 1.3 certificate (or `WRQ_MANAGER_CERT_SHA256`).
        #[arg(long)]
        manager_cert_sha256: Option<String>,
    },
    /// Enforce placement expiry independently of the pool runner.
    #[command(name = "watchdog", alias = "placement-expiry")]
    PlacementExpiry {
        /// Private local placement expiry directory shared with the runner.
        #[arg(long)]
        state_dir: PathBuf,
        /// Make one pass and report any fault without retrying.
        #[arg(long)]
        once: bool,
    },
    /// Print the version and the protocol version this build speaks.
    Version {
        /// Print, as JSON, the protocol and ledger schema this build has, which a runner checks
        /// against a version's `manifest.toml` before it switches to it.
        #[arg(long)]
        check: bool,
        /// Ask the runner which version it runs. This client's own line is the default.
        #[arg(long, conflicts_with = "check")]
        runner: bool,
        /// List versions in the runner's volume.
        #[arg(long, requires = "runner")]
        all: bool,
        /// Print full version names, as used in manifests and volume paths.
        #[arg(long, conflicts_with = "check")]
        long: bool,
    },
    /// Read the runner's host config file again: jobs admitted afterwards get the new sizes, CPU
    /// lists and `may_borrow`; running jobs are untouched, and a bad file changes nothing.
    Reload,
    /// Build and apply a runner version, or issue one update command over HTTP.
    #[command(args_conflicts_with_subcommands = true)]
    Update {
        /// Wait for staging without applying the version.
        #[arg(long)]
        build_only: bool,
        /// Make one request without waiting for the build or switch.
        #[command(subcommand)]
        command: Option<UpdateCommand>,
    },
    /// Submit a named container job and wait; interrupt cancels it.
    Run(JobArgs),
    /// Submit a named job and print its id.
    Submit(JobArgs),
    /// Compute the canonical source tree and archive SHA-256 digests without submitting a job.
    SourceDigest(SourceDigestArgs),
    /// Wait for a job's verdict, streaming output if still live; interrupt leaves it running.
    Wait {
        /// Job id.
        id: String,
        /// Replay retained output even if the job has already ended.
        #[arg(long)]
        replay: bool,
        /// Also print the lines of the job's sidecars, which are left out by default.
        #[arg(long)]
        sidecars: bool,
        /// Print a compact structured summary after the job ends instead of streaming raw logs.
        #[arg(long)]
        summary: bool,
        /// Emit the `--summary` output as JSON.
        #[arg(long, requires = "summary")]
        json: bool,
    },
    /// Show jobs in the current worktree, or with `--runner` what the runner uses of its own.
    Status(StatusArgs),
    /// List jobs in the current worktree.
    Ls(LsArgs),
    /// Cancel a job by id, or the latest job in this scope.
    Cancel {
        /// Job id (normally in the current worktree).
        id: Option<String>,
        /// Cancel all live jobs of this worktree or of --project (Manager only).
        #[arg(long, conflicts_with = "id")]
        all: bool,
        /// Exact project name for --all.
        #[arg(long, requires = "all")]
        project: Option<String>,
        #[command(flatten)]
        manager: ManagerArgs,
    },
    /// Change a queued job's numeric priority.
    Priority {
        /// Job id.
        id: String,
        /// Higher numbers are considered first.
        #[arg(allow_hyphen_values = true)]
        priority: i32,
    },
    /// Hold or release the whole queue, on every host, or say what a restart waits for.
    Queue {
        /// Queue operation.
        #[command(subcommand)]
        command: QueueCommand,
    },
    /// Preview image retention.
    Images {
        /// Image operation.
        #[command(subcommand)]
        command: ImagesCommand,
    },
    /// Forgejo CI through wrq.
    Forgejo {
        /// Forgejo operation.
        #[command(subcommand)]
        command: ForgejoCommand,
    },
    /// Authenticate this CLI with the coordinator via OIDC and save the bearer token.
    Login {
        /// Optional OIDC provider name (defaults to the coordinator's first configured provider).
        #[arg(long)]
        provider: Option<String>,
    },
    /// Remove the saved CLI authentication token.
    Logout,
    /// The commands about this machine's own client.
    #[command(flatten)]
    Client(ClientCommand),
    /// Execute one versioned JSON verb inside the runner container.
    Vm {
        /// JSON request verb.
        verb: String,
    },
    /// Serve the single-host coordinator, polling local Docker.
    Serve {
        /// Host config TOML.
        #[arg(long)]
        config: PathBuf,
        /// Host label on Docker resources (or `WRQ_HOST`; defaults to `local`).
        #[arg(long)]
        host: Option<String>,
        /// Compressed archive cap in bytes (expanded cap is eight times this).
        #[arg(long, default_value_t = 67_108_864)]
        archive_cap: u64,
    },
}

/// Local mgr operations.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum MgrCommand {
    /// Print only the existing mgr public key.
    Id {
        /// Coordinator mgr/pool TOML.
        #[arg(long, alias = "config")]
        pool: PathBuf,
    },
}

/// Single-call runner update commands.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum UpdateCommand {
    /// Check the configured branch and its gate now.
    Check,
    /// Show the current version, latest check, hold, builds and recent history.
    Status,
    /// Request a build without waiting for publication.
    Build {
        /// Build this full commit SHA from the configured branch.
        #[arg(long, requires = "allow_unverified")]
        commit: Option<String>,
        /// Accept a commit without green gate evidence.
        #[arg(long)]
        allow_unverified: bool,
    },
    /// Hold scheduled update checks.
    Hold,
    /// Release the scheduled update hold.
    Unhold,
    /// Apply a staged version.
    Apply {
        /// Version to apply.
        version: Option<String>,
        /// Confirm a change to the ledger schema.
        #[arg(long)]
        confirm_schema: bool,
    },
    /// Switch back to the version the running version replaced.
    Rollback,
}

/// Client commands, including checks that contact a forge directly.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ClientCommand {
    /// Inspect GitHub Actions jobs.
    Github {
        /// GitHub operation.
        #[command(subcommand)]
        command: GithubCommand,
    },
    /// Inspect Gitea Actions jobs.
    Gitea {
        /// Gitea operation.
        #[command(subcommand)]
        command: GiteaCommand,
    },
    /// Show host CPU topology and home CPUs.
    Hosts {
        /// Print the host records as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The client's global config: which Docker context reaches the runner, and its container.
    Config {
        /// Config operation.
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Replace this client with the one the runner runs (protocol and ledger always match), checked
    /// against the runner's sha256; the previous one stays as `wrq.old`. Prints the old and new
    /// version. Fetches from `WRQ_URL` (default `https://wrq.pve.local`), else through the Docker
    /// context.
    SelfUpdate {
        /// The directory whose `wrq` to replace, instead of the running executable.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Install the runner's client: as `wrq self-update`, into `--to`, else `/usr/local/bin` if
    /// writable, else `~/.local/bin`.
    Install {
        /// The directory to put `wrq` in.
        #[arg(long)]
        to: Option<PathBuf>,
    },
}

/// The client's config file, `$XDG_CONFIG_HOME/wrq/config.toml`.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ConfigCommand {
    /// Print the effective client settings and where each came from: `flag`, `env`,
    /// `file <path>` or `default`.
    Show {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a key into the config file.
    Set {
        /// `context`, `runner`, `url` or `owner` (the submitter label).
        key: String,
        /// The value to set.
        value: String,
    },
    /// Ask the context's daemon whether it has the runner container, and say what is wrong if not.
    Check,
}

/// What `wrq forgejo` does.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ForgejoCommand {
    /// Read the two Forgejo secrets as the poll and the one-job do: say which format the runner
    /// registration is, which instance and runner uuid it names, and whether the instance accepts
    /// the API token (`ok`, or Forgejo's error). Prints no token; exits 1 when a check fails.
    /// Run it where the secrets are, in the runner's container.
    Check {
        /// Host config TOML, whose `[forges.<name>]` table names the secrets.
        #[arg(long, default_value = "/etc/wrq/host.toml")]
        config: PathBuf,
    },
}

/// What `wrq github` does.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum GithubCommand {
    /// List queued jobs of queued runs and their requested sizes. Starts nothing.
    Check {
        /// Host config TOML with one GitHub table or an explicitly selected name.
        #[arg(long, default_value = "/etc/wrq/host.toml", conflicts_with = "pool")]
        config: PathBuf,
        /// Pool TOML from which to read the selected host's config and accept list.
        #[arg(long, requires = "host")]
        pool: Option<PathBuf>,
        /// Name of the host to inspect in the pool file.
        #[arg(long, requires = "pool")]
        host: Option<String>,
        /// Name of the GitHub table to inspect when more than one is configured.
        #[arg(long)]
        forge: Option<String>,
    },
}

/// What `wrq gitea` does.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum GiteaCommand {
    /// List the queued Gitea jobs visible to the admin API token. Starts nothing.
    /// Exits 1 after printing a listing that cannot prove the queue was fully observed.
    Check {
        /// Gitea API base URL, including `/api/v1`.
        #[arg(long)]
        api_url: String,
        /// Private file (mode 600) containing the Gitea API token.
        #[arg(long)]
        token_file: PathBuf,
    },
}

/// The hold of the whole queue.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum QueueCommand {
    /// Start no new job on any host: running jobs continue, queued jobs wait in order, and jobs
    /// submitted meanwhile are queued. The hold survives restarts; `release` ends it.
    Hold {
        /// Why, for whoever finds the queue held; `status` shows it.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Let the queue start jobs again, in order.
    Release,
    /// Say whether the queue is held and what a restart waits for: the running jobs with their
    /// time left against their cap, and when the hosts are idle at the latest.
    Status,
}

/// The Manager credential path for a job control.
#[derive(Debug, PartialEq, Eq, clap::Args)]
pub struct ManagerArgs {
    /// Private credential file; defaults to WRQ_MANAGER_CREDENTIAL_FILE.
    #[arg(long, value_name = "PATH")]
    pub manager_credential: Option<std::path::PathBuf>,
}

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

/// Parse the command line into the command and the `--context` flag.
///
/// # Errors
/// When the arguments are not a command wrq knows, or clap's help or version output was asked for.
pub fn parse<I, T>(args: I) -> Result<(Command, Option<String>), clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    Cli::try_parse_from(args).map(|cli| (cli.command, cli.context))
}

/// Run a command, writing its output to `out`.
pub fn run(command: &Command, out: &mut impl Write) -> ExitCode {
    let _timing = matches!(command, Command::Run(_) | Command::Wait { .. })
        .then(crate::http_transport::CommandTiming::start)
        .flatten();
    if matches!(command, Command::Run(args) if args.json) {
        eprintln!("error: --json is not available for run: stdout carries the job's output; use submit --json, then wait");
        return ExitCode::from(2);
    }
    if matches!(command, Command::Run(args) if args.from.is_some()) {
        eprintln!("error: --from is only available for submit");
        return ExitCode::from(2);
    }
    match command {
        Command::Version {
            check,
            runner: false,
            long,
            ..
        } => match writeln!(
            out,
            "{}",
            if *check {
                wrq_coordinator::check_line()
            } else {
                version_line(*long)
            }
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::from(EXIT_WRQ_ERROR),
        },
        other => match crate::client::execute(other, out) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                if let Some(selection) = error.downcast_ref::<crate::tla_select::SelectError>() {
                    eprintln!("{selection}");
                    return ExitCode::from(2);
                }
                if let Some(unsupported @ wrq_core::JobFileError::UnsupportedEngine { .. }) = error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<wrq_core::JobFileError>())
                {
                    eprintln!("wrq: {unsupported}");
                    return ExitCode::from(2);
                }
                eprintln!("wrq: {error:#}");
                let code = if error.is::<crate::transport::ConnectionFault>()
                    || error.is::<crate::transport::ExecDeadline>()
                {
                    69
                } else if let Some(fault) = error.downcast_ref::<crate::transport::RemoteFault>() {
                    fault.code
                } else if error.downcast_ref::<std::io::Error>().is_some() {
                    70
                } else {
                    64
                };
                ExitCode::from(code)
            }
        },
    }
}

/// `wrq <executable version> (protocol <n>, build <id>)`.
pub(crate) fn version_line(long: bool) -> String {
    version_line_with_build(long, option_env!("WRQ_BUILD_ID"))
}

/// Format the version line with or without checkout metadata.
pub(super) fn version_line_with_build(long: bool, build: Option<&str>) -> String {
    let full = wrq_coordinator::built_version();
    let version = if long {
        full.into()
    } else {
        wrq_core::short_version(&full)
    };
    let build = build.unwrap_or("unknown build (reinstall with just install)");
    format!(
        "wrq {version} (protocol {}, build {build})",
        wrq_core::PROTOCOL_VERSION
    )
}
