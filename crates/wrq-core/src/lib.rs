//! The core of wrq: the job model and the ledger. Pure code over state values, with no Docker, so
//! its rules are testable without containers (book: `using/jobs.md` and `operating/scheduling.md`).

mod checking;
mod cluster;
mod jobs;
mod policy;
mod scheduling;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_contents;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_contents_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_id;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_id_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::host_config;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::host_config_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::host_contact;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::host_contact_model_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::host_contact_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_accept;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_load;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::tests_pool;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::compose;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::compose_override;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::compose_override_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::compose_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job_env;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job_file;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job_file_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job_file_units;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::job_file_units_tests;
pub use jobs::tools_volume;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::units;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use jobs::units_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::history_policy;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::image_prune;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::image_prune_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::image_report;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::protocol;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::protocol_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use policy::version;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::cpu_pressure;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::cpu_profile;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::cpu_profile_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::cpu_topology;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::disk_guard;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::ledger;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::ledger_name_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::ledger_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::ledger_topology_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::lending_topology_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::overload_freeze;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::overload_freeze_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::pinning;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::pinning_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::placement;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::planner;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::planner_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::start_estimate;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::start_estimate_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::topology_pinning;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::topology_pinning_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::waiting_numbers;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use scheduling::waiting_numbers_tests;

pub use cluster::auth_config::{AuthConfig, OidcProviderConfig};
pub use cluster::elastic_sizing::{
    size_elastic_group, ElasticDemandJob, ElasticGroupPolicy, ElasticGroupSnapshot,
    ElasticSizingDecision, ElasticSizingReason,
};
pub use cluster::recordless_cancel::{
    decide_recordless_cancel, host_lost_requires_start_refusal, recordless_safe_to_release,
    AttemptRecordPresence, RecordlessCancelAction,
};
pub use cluster::runner_accept::{AcceptAction, AcceptEvent, RunnerAcceptState};
pub use compose::{AnonymousMount, Compose, ComposeError, MountProblem};
pub use compose_override::{
    compose_override, ComposeOverride, OverrideError, OverrideRequest, COMPONENT_CI_TASK,
    COMPONENT_JOB, LABEL_COMPONENT, LABEL_HOST, LABEL_JOB, LABEL_MANAGED,
};
pub use cpu_pressure::CpuPressure;
pub use cpu_profile::{profile_fits, ProfileDemand};
pub use cpu_topology::{
    CpuFacts, CpuKind, CpuTopology, CpuTopologyEntry, CpuTopologyError, CpuTopologySource,
};
pub use disk_guard::{DiskPolicy, DiskSpace, DiskWriteReading, StateVolumeSize, StorageMount};
pub use history_policy::HistoryPolicy;
pub use host_config::{
    default_image_count_warn, default_image_inspect_batch, stored_host_config, BuildQuota,
};
pub use host_config::{
    validate_update, AdmitByHistory, AdmitByLoad, ConfigError, CpuId, CpuPercentile, CpuPolicy,
    CriticalPolicy, ForgeConfig, ForgejoConfig, ForgejoScope, GiteaConfig, GithubAuth,
    GithubConfig, GithubScope, GitlabConfig, GitlabScope, HostConfig, LogPolicy, MemoryAging,
    OverloadThresholds, RetentionPolicy, SizeSpec, ToolsPolicy, UpdateConfig, UpdateSource,
    ENGINE_LOG_CAP_MIB,
};
pub use host_contact::{
    host_lost_message, job_contact, ContactPolicy, HostChange, HostContact, HostEvent, HostState,
    JobAction, JobContact,
};
pub use image_prune::{plan_image_prune, Eligibility, ImageInfo, ImagePrunePlan, ImagePruneReason};
pub use image_report::ImageReport;
pub use job::{JobId, JobKind, JobRequest, Side, Size};
pub use job_env::JobEnv;
pub use job_file::{
    find_job_file, ContainerJob, JobFile, JobFileError, Kind, MemoryCap, MemorySplit, Resources,
    SidecarCap, JOB_FILE_NAME,
};
pub use job_file_units::{Memory, Timeout, UnitError as JobUnitError};
pub use ledger::{
    Admission, Ledger, QueueHold, ReclaimPlan, SubmitError, UnstartedAdmission, RAMP_QUIET_SECS,
};
pub use overload_freeze::{overload_action, OverloadAction, OverloadJob};
pub use placement::{
    HostSnapshot, OwnerPolicy, PlacementEffect, PlacementEngine, PlacementEvent, PlacementPolicy,
    PlacementSnapshot, PlacementStrategy,
};
pub use planner::{plan, MachineState, PlacementTarget, Plan, PlanAction, RunningJob, WaitingJob};
pub use policy::{
    duration_text,
    unix_millis::{format_utc_millis, optional_utc_text, utc_millis, utc_text, UnixMillis},
};
pub use pool::{
    Outlook, PlacementLeasePolicy, Pool, PoolAdmission, PoolError, PoolForgeSource, PoolHost,
    PoolJob, PoolJobSource, PoolWaitingView, RetiredPlacement,
};
pub use pool_accept::{matches_glob, PoolAccept};
pub use pool_load::{CpuLoads, PoolLoad};
pub use protocol::{accepts, accepts_from, INTAKE_REPLY_SECS, PROTOCOL_VERSION};
pub use start_estimate::{
    estimate_start, render_start_estimate, EstimateHolder, EstimateInput, EstimateTiming,
    StartEstimate,
};
pub use tests_pool::{TestsPool, TestsShare};
pub use tla::{
    tla_expectation, CfgTable, Engine, Expectation, QuintJob, Simulate, TlaCfg, TlaCfgSettings,
    TlaInput, TlaJob, TlaPolicy,
};
pub use tla_contents::{
    collect as collect_tla, collect_with_extra as collect_tla_with_extra,
    is_safe_path as is_safe_model_path, Contents as TlaContents, Error as TlaContentError,
    File as TlaFile, Limits as TlaLimits,
};
pub use tla_id::{id as tla_id, jar_version, manifest as tla_manifest, sha256};
pub use topology_pinning::{pick_cpus, CpuPick, CpuSet, KindPolicy, WaitReason};
pub use units::{parse_duration_secs, parse_memory_mib, UnitError};
pub use version::{
    format_utc_stamp, is_runner_version, parse_utc_stamp, short_version, version_commit,
    version_order,
};
pub use waiting_numbers::{
    typical_wait_holder_duration, waiting_sentence, FirstEnd, HolderInfo, WaitingCountedCpus,
    WaitingCountedMemory, WaitingEstimate, WaitingNumbers,
};
