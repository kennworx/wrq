//! Host configuration validation errors.
//! Names the operator input responsible for each refused configuration.

use super::CpuId;
use crate::units::UnitError;

/// Why a host config was refused.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A zero sweep duration would bypass the schedule or the age floor.
    #[error("host config `{0}` must be positive")]
    ZeroImageDuration(&'static str),
    /// An image build limit is zero or exceeds the engine's range.
    #[error("build requires positive CPUs and a representable positive memory limit")]
    InvalidBuildQuota,
    /// Unknown core kind policy in a host config key.
    #[error("host config `{key}`: unknown CPU policy `{value}`")]
    BadCpuPolicy {
        /// The configuration key.
        key: String,
        /// The invalid value.
        value: String,
    },
    /// Explicit topology does not cover exactly the configured CPUs.
    #[error("host config `cpus.topology` must describe exactly the configured CPUs")]
    TopologyCpuMismatch,
    /// Invalid explicit CPU topology.
    #[error("{0}")]
    BadCpuTopology(#[from] crate::CpuTopologyError),
    /// The text is not TOML of the expected shape.
    #[error("the host config is not valid: {0}")]
    Toml(#[from] toml::de::Error),
    /// A memory or duration value is malformed.
    #[error("host config `{field}`: {source}")]
    Unit {
        /// The key that holds the value.
        field: String,
        /// What is wrong with it.
        source: UnitError,
    },
    /// A duration does not fit its persisted resolution or range.
    #[error("host config `{field}` must be expressed in {requirement}")]
    UnstorableDuration {
        /// The operator configuration key.
        field: &'static str,
        /// The supported resolution and range.
        requirement: &'static str,
    },
    /// A CPU id appears twice, in one list or in both.
    #[error("CPU {0} is listed more than once in the host config")]
    CpuListedTwice(CpuId),
    /// The reserve leaves no usable memory.
    #[error(
        "the memory reserve ({reserve_mib} MiB) must be below the host's memory ({total_mib} MiB)"
    )]
    ReserveTooLarge {
        /// The host's memory, in MiB.
        total_mib: u64,
        /// The reserve, in MiB.
        reserve_mib: u64,
    },
    /// A size asks for no CPUs or no memory.
    #[error("host config `sizes.{size}.{field}` must be above zero")]
    ZeroSize {
        /// The size's name.
        size: &'static str,
        /// The key that is zero.
        field: &'static str,
    },
    /// The obsolete single-forge TOML section was present.
    #[error(
        "host config `[forgejo]` is no longer accepted; use `[forges.<name>]` with `kind = \"forgejo\"`"
    )]
    LegacyForgejoSection,
    /// A named forge has a missing or unsupported kind, or fields invalid for its kind.
    #[error("host config `forges.{name}`: {reason}")]
    InvalidForge {
        /// The table name.
        name: String,
        /// The configuration error.
        reason: String,
    },
    /// The `[update]` table is missing fields required by its selected source.
    #[error("host config `[update]`: {0}")]
    InvalidUpdate(&'static str),
    /// The shared tools cap is not a positive size.
    #[error("host config `tools.max_size`: {0}")]
    BadToolsSize(crate::JobUnitError),
    /// Image retention must keep at least one version.
    #[error("host config `images.keep_versions` must be above zero")]
    ZeroImageVersions,
    /// Declared base image retention must keep at least one version.
    #[error("host config `images.keep_base_versions` must be above zero")]
    ZeroBaseImageVersions,
    /// A reservation duration is zero or too large for the ledger clock.
    #[error("host config `{0}` must be a positive duration expressible in milliseconds")]
    AdmissionDuration(String),
    /// The container memory cap is zero, which would run no container job.
    #[error("host config `container.memory_cap` must be above zero")]
    ZeroContainerCap,
    /// A configured exclusive container cap must be positive.
    #[error("host config `exclusive_container_memory_cap_mib` must be above zero")]
    ZeroExclusiveContainerCap,
    /// The container borrowing cap exceeds the TLA CPU set.
    #[error("host config `container.borrow_tla_max_cpus` exceeds the TLA CPU count")]
    InvalidBorrowTlaCap,
    /// A contact time is zero, so the host would be judged lost at once.
    #[error("host config `contact.{0}` must be above zero")]
    ZeroContact(&'static str),
    /// A history limit is zero, so the history would keep nothing.
    #[error("host config `history.{0}` must be above zero")]
    ZeroHistory(&'static str),
    /// The load brake thresholds are not ordered percentages.
    #[error(
        "host config `[admit_by_load]` requires 0 <= resume_pressure_pct < hold_pressure_pct <= 100"
    )]
    BadLoadThresholds,
    /// The cap must lie in the supported range.
    #[error(
        "host config `[admit_by_load]` requires 0 < admit_below_load_pct <= target_load_pct <= 100"
    )]
    BadPoolLoadThresholds,
    /// The eligible contention share is not a fraction.
    #[error("host config `admit_by_load.contention_max_share` must be between 0 and 1")]
    BadContentionMaxShare,
    /// An admission history setting is invalid.
    #[error("host config `admit_by_history.{0}` {1}")]
    BadAdmissionHistory(&'static str, &'static str),
    /// Invalid window or thresholds for overload freeze.
    #[error(
        "overload_freeze needs a positive window, live_percent in 1..=100 and 0 < unfreeze_percent < freeze_percent"
    )]
    BadOverloadThresholds,
    /// The removed tests pool table was supplied.
    #[error(
        "remove `[pools.tests]` from the host config: the tests pool is always on, using `[cpus] general` with hard CPU quotas"
    )]
    RemovedTestsPoolTable,
    /// A lent pool needs general CPUs to receive borrowers when TLA CPUs are reclaimed.
    #[error("host config `lend_tla_as_pool` requires nonempty `[cpus] general` for reclaim")]
    LentPoolNeedsGeneralCpus,
    /// CI lending needs the lent pool to be enabled first.
    #[error("lend_ci_as_pool requires lend_tla_as_pool")]
    CiLendingNeedsLentPool,
    /// The scratch directory must be absolute.
    #[error("host config `storage.scratch_dir` must be an absolute path")]
    InvalidScratchDir,
    /// A declared shared volume name is empty or contains invalid characters.
    #[error("host config `storage.shared_volumes` entry `{0}` must be a non-empty volume name")]
    InvalidSharedVolume(String),
    /// The engine log directory must be absolute.
    #[error("host config `logs.dir` must be an absolute path")]
    InvalidLogDir,
    /// The deploy load threshold must be finite and non-negative.
    #[error("deploy_max_load must be a non-negative finite number")]
    InvalidDeployMaxLoad,
    /// A disk floor is zero, or a percentage is above a hundred.
    #[error("host config `disk.{0}` must be {1}")]
    BadDisk(&'static str, &'static str),
}
