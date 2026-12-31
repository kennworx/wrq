//! Operator host TOML parsing and resource validation.
//! Builds the host config after checking CPU, memory, storage, and policy inputs.

use super::{
    default_cpu_mix, default_deploy_max_load, default_image_count_warn,
    default_image_inspect_batch, default_image_job_min_age, default_image_prepared_min_age,
    default_image_sweep_interval, default_image_teardown_grace, default_recovery_parallelism,
    image_duration, parse_cpu_policy, parse_forge, read_admission, read_operator_admit_by_load,
    unit, validate_update, AdmitByHistory, AdmitByLoad, BuildQuota, ConfigError, CpuId, CpuPolicy,
    CriticalPolicy, HostConfig, LogPolicy, MemoryAging, MetricRetention, OverloadThresholds,
    RawBuild, RawImages, RetentionPolicy, SizeSpec, Sizes, StoragePolicy, ToolsPolicy,
    UpdateConfig,
};
use crate::{
    disk_guard::DiskPolicy,
    history_policy::HistoryPolicy,
    host_contact::ContactPolicy,
    job::Size,
    tests_pool::TestsPool,
    units::{parse_duration_secs, parse_memory_mib},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default = "default_recovery_parallelism")]
    recovery_parallelism: std::num::NonZeroUsize,
    #[serde(default = "default_deploy_max_load")]
    // Validated here so the deploy-only setting in host.toml can survive reload and startup.
    deploy_max_load: f64,
    #[serde(default)]
    allow_privileged: bool,
    cpus: RawCpus,
    memory: RawMemory,
    #[serde(default)]
    sizes: RawSizes,
    #[serde(default)]
    tla: crate::TlaPolicy,
    #[serde(default)]
    contact: RawContact,
    #[serde(default)]
    history: RawHistory,
    #[serde(default)]
    metrics: MetricRetention,
    #[serde(default)]
    retention: RetentionPolicy,
    #[serde(default)]
    disk: RawDisk,
    #[serde(default)]
    storage: StoragePolicy,
    #[serde(default)]
    logs: LogPolicy,
    #[serde(default)]
    forgejo: Option<toml::Value>,
    #[serde(default)]
    forges: std::collections::BTreeMap<String, toml::Table>,
    manager_credential_file: Option<std::path::PathBuf>,
    update: Option<UpdateConfig>,
    #[serde(default)]
    tools: RawTools,
    #[serde(default)]
    images: RawImages,
    image_sweep_interval: Option<String>,
    image_count_warn: Option<u64>,
    image_inspect_batch: Option<std::num::NonZeroUsize>,
    image_job_min_age: Option<String>,
    image_prepared_min_age: Option<String>,
    image_teardown_grace: Option<String>,
    #[serde(default)]
    container: RawContainer,
    exclusive_container_memory_cap_mib: Option<u64>,
    #[serde(default)]
    build: RawBuild,
    #[serde(default)]
    pools: RawPools,
    #[serde(default)]
    admit_by_history: AdmitByHistory,
    #[serde(default, deserialize_with = "read_operator_admit_by_load")]
    admit_by_load: AdmitByLoad,
    #[serde(default, deserialize_with = "read_admission")]
    admission: Option<MemoryAging>,
    #[serde(default)]
    lend_tla_as_pool: bool,
    #[serde(default)]
    lend_ci_as_pool: bool,
    #[serde(default)]
    freeze_on_overload: bool,
    #[serde(default)]
    overload_freeze: OverloadThresholds,
    #[serde(default)]
    critical: CriticalPolicy,
    #[serde(default)]
    placement: crate::PlacementPolicy,
    #[serde(default)]
    auth: Option<crate::AuthConfig>,
}

fn image_sweep_durations(raw: &RawConfig) -> Result<(u64, u64, u64, u64), ConfigError> {
    Ok((
        image_duration(
            raw.image_sweep_interval.as_deref(),
            "image_sweep_interval",
            default_image_sweep_interval(),
        )?,
        image_duration(
            raw.image_job_min_age.as_deref(),
            "image_job_min_age",
            default_image_job_min_age(),
        )?,
        image_duration(
            raw.image_prepared_min_age.as_deref(),
            "image_prepared_min_age",
            default_image_prepared_min_age(),
        )?,
        image_duration(
            raw.image_teardown_grace.as_deref(),
            "image_teardown_grace",
            default_image_teardown_grace(),
        )?,
    ))
}

fn memory_caps(
    pool: Option<&str>,
    exclusive: Option<u64>,
) -> Result<(Option<u64>, Option<u64>), ConfigError> {
    let pool = pool
        .map(|text| unit("container.memory_cap", parse_memory_mib(text)))
        .transpose()?;
    if pool == Some(0) {
        return Err(ConfigError::ZeroContainerCap);
    }
    if exclusive == Some(0) {
        return Err(ConfigError::ZeroExclusiveContainerCap);
    }
    Ok((pool, exclusive))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTools {
    max_size: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPools {
    // Detect even an empty table or one whose old keys have invalid values.
    tests: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawContainer {
    memory_cap: Option<String>,
    #[serde(default)]
    may_borrow_tla: bool,
    #[serde(default)]
    borrow_tla_max_cpus: u32,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawHistory {
    keep_runs: Option<u32>,
    max_disk: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDisk {
    min_free: Option<String>,
    min_free_percent: Option<u64>,
    device: Option<String>,
    daily_write_warn: Option<u64>,
    #[serde(default)]
    storage_mounts: Vec<crate::disk_guard::StorageMount>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawContact {
    silent_after: Option<String>,
    down_after: Option<String>,
    lost_grace: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCpus {
    tla: Vec<CpuId>,
    general: Vec<CpuId>,
    topology: Option<Vec<crate::CpuTopologyEntry>>,
    policy: Option<String>,
    #[serde(default = "default_cpu_mix")]
    mix: bool,
    #[serde(default)]
    jobs: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMemory {
    total: String,
    reserve: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSizes {
    small: Option<RawSize>,
    medium: Option<RawSize>,
    big: Option<RawSize>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSize {
    cpus: Option<u32>,
    memory: Option<String>,
    time_cap: Option<String>,
    may_borrow: Option<bool>,
    disk_cap: Option<String>,
}

fn validate_deploy_max_load(limit: f64) -> Result<(), ConfigError> {
    if !limit.is_finite() || limit < 0.0 {
        return Err(ConfigError::InvalidDeployMaxLoad);
    }
    Ok(())
}

fn parse_raw_config(text: &str) -> Result<(RawConfig, BuildQuota), ConfigError> {
    let raw: RawConfig = toml::from_str(text)?;
    if raw.forgejo.is_some() {
        return Err(ConfigError::LegacyForgejoSection);
    }
    if raw.pools.tests.is_some() {
        return Err(ConfigError::RemovedTestsPoolTable);
    }
    validate_deploy_max_load(raw.deploy_max_load)?;
    super::snapshot::validate_operator_durations(
        &raw.metrics,
        &raw.retention,
        &raw.admit_by_load,
        &raw.admit_by_history,
        &raw.overload_freeze,
    )?;
    raw.admit_by_history.validate()?;
    if raw.admit_by_history.contention_host_pct.is_some() {
        eprintln!("wrq: host config admit_by_history.contention_host_pct: deprecated, ignored");
    }
    if raw.admit_by_load.hold_pressure_pct > 100
        || raw.admit_by_load.resume_pressure_pct >= raw.admit_by_load.hold_pressure_pct
    {
        return Err(ConfigError::BadLoadThresholds);
    }
    let load = &raw.admit_by_load;
    if load.admit_below_load_pct == 0
        || load.admit_below_load_pct > load.target_load_pct
        || load.target_load_pct > 100
    {
        return Err(ConfigError::BadPoolLoadThresholds);
    }
    if !(0.0..=1.0).contains(&load.contention_max_share) {
        return Err(ConfigError::BadContentionMaxShare);
    }
    raw.overload_freeze.validate()?;
    if raw.lend_tla_as_pool && raw.cpus.general.is_empty() {
        return Err(ConfigError::LentPoolNeedsGeneralCpus);
    }
    if raw.lend_ci_as_pool && !raw.lend_tla_as_pool {
        return Err(ConfigError::CiLendingNeedsLentPool);
    }
    validate_update(raw.update.as_ref())?;
    let build = raw.build.quota()?;
    Ok((raw, build))
}

fn memory_sizes(raw: &RawMemory) -> Result<(u64, u64), ConfigError> {
    let total_mib = unit("memory.total", parse_memory_mib(&raw.total))?;
    let reserve_mib = unit("memory.reserve", parse_memory_mib(&raw.reserve))?;
    if reserve_mib >= total_mib {
        return Err(ConfigError::ReserveTooLarge {
            total_mib,
            reserve_mib,
        });
    }
    Ok((total_mib, reserve_mib))
}

fn validate_storage_paths(raw: &RawConfig) -> Result<(), ConfigError> {
    if raw
        .storage
        .scratch_dir
        .as_ref()
        .is_some_and(|path| !path.is_absolute())
    {
        return Err(ConfigError::InvalidScratchDir);
    }
    if !raw.logs.dir.is_absolute() {
        return Err(ConfigError::InvalidLogDir);
    }
    for name in &raw.storage.shared_volumes {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ConfigError::InvalidSharedVolume(name.clone()));
        }
    }
    Ok(())
}

/// Refuse a CPU id that is listed twice; both lists are sorted.
fn check_distinct(tla: &[CpuId], general: &[CpuId]) -> Result<(), ConfigError> {
    let mut all: Vec<CpuId> = tla.iter().chain(general).copied().collect();
    all.sort_unstable();
    match all.windows(2).find(|pair| pair.first() == pair.get(1)) {
        Some(pair) => Err(ConfigError::CpuListedTwice(
            pair.first().copied().unwrap_or_default(),
        )),
        None => Ok(()),
    }
}

/// The contact times: the defaults with the config's fields laid over them, each above zero.
fn contact_policy(raw: RawContact) -> Result<ContactPolicy, ConfigError> {
    let mut policy = ContactPolicy::default();
    for (key, text, delay) in [
        ("silent_after", raw.silent_after, &mut policy.silent_after),
        ("down_after", raw.down_after, &mut policy.down_after),
        ("lost_grace", raw.lost_grace, &mut policy.lost_grace),
    ] {
        if let Some(text) = text {
            *delay = std::time::Duration::from_secs(unit(
                &format!("contact.{key}"),
                parse_duration_secs(&text),
            )?);
        }
        if delay.is_zero() {
            return Err(ConfigError::ZeroContact(key));
        }
    }
    Ok(policy)
}

/// The history limits: the defaults with the config's fields laid over them, each above zero.
fn history_policy(raw: RawHistory) -> Result<HistoryPolicy, ConfigError> {
    let mut policy = HistoryPolicy::default();
    if let Some(keep) = raw.keep_runs {
        policy.keep_runs = keep;
    }
    if let Some(text) = raw.max_disk {
        policy.max_disk_mib = unit("history.max_disk", parse_memory_mib(&text))?;
    }
    for (key, zero) in [
        ("keep_runs", policy.keep_runs == 0),
        ("max_disk", policy.max_disk_mib == 0),
    ] {
        if zero {
            return Err(ConfigError::ZeroHistory(key));
        }
    }
    Ok(policy)
}

/// The disk floor: the defaults with the config's fields laid over them.
fn disk_policy(raw: RawDisk) -> Result<DiskPolicy, ConfigError> {
    let mut policy = DiskPolicy::default();
    if let Some(text) = raw.min_free {
        policy.min_free_mib = unit("disk.min_free", parse_memory_mib(&text))?;
    }
    if let Some(percent) = raw.min_free_percent {
        policy.min_free_percent = percent;
    }
    if let Some(device) = raw.device {
        if device.is_empty()
            || !device
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(ConfigError::BadDisk("device", "a block device name"));
        }
        policy.device = Some(device);
    }
    if let Some(warn) = raw.daily_write_warn {
        policy.daily_write_warn = warn;
    }
    for (index, mount) in raw.storage_mounts.iter().enumerate() {
        if !mount.host.is_absolute()
            || !mount.container.is_absolute()
            || [&mount.host, &mount.container].iter().any(|path| {
                path.components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
            })
            || raw
                .storage_mounts
                .iter()
                .take(index)
                .any(|other| other.host == mount.host || other.container == mount.container)
        {
            return Err(ConfigError::BadDisk(
                "storage_mounts",
                "absolute and distinct paths",
            ));
        }
    }
    policy.storage_mounts = raw.storage_mounts;
    if policy.min_free_mib == 0 {
        return Err(ConfigError::BadDisk("min_free", "above zero"));
    }
    if policy.min_free_percent > 100 {
        return Err(ConfigError::BadDisk("min_free_percent", "at most 100"));
    }
    Ok(policy)
}

/// A size's defaults, which a `[sizes.<name>]` table overrides field by field.
fn default_spec(size: Size) -> SizeSpec {
    let (cpus, memory_gib, time_cap_secs, may_borrow) = match size {
        Size::Small => (4, 20, 5 * 60, true),
        Size::Medium => (8, 45, 30 * 60, true),
        Size::Big => (16, 90, 3 * 3600, false),
    };
    SizeSpec {
        cpus,
        memory_mib: memory_gib * 1024,
        time_cap_secs,
        may_borrow,
        disk_cap_mib: None,
    }
}

/// A size's spec: its defaults with the config's fields laid over them.
fn size_spec(size: Size, raw: Option<RawSize>) -> Result<SizeSpec, ConfigError> {
    let raw = raw.unwrap_or_default();
    let mut spec = default_spec(size);
    let field = |key: &str| format!("sizes.{}.{key}", size.name());
    if let Some(cpus) = raw.cpus {
        spec.cpus = cpus;
    }
    if let Some(memory) = raw.memory {
        spec.memory_mib = unit(&field("memory"), parse_memory_mib(&memory))?;
    }
    if let Some(time_cap) = raw.time_cap {
        spec.time_cap_secs = unit(&field("time_cap"), parse_duration_secs(&time_cap))?;
    }
    if let Some(may_borrow) = raw.may_borrow {
        spec.may_borrow = may_borrow;
    }
    if let Some(disk_cap) = raw.disk_cap {
        spec.disk_cap_mib = Some(unit(&field("disk_cap"), parse_memory_mib(&disk_cap))?);
    }
    for (key, zero) in [
        ("cpus", spec.cpus == 0),
        ("memory", spec.memory_mib == 0),
        ("disk_cap", spec.disk_cap_mib == Some(0)),
    ] {
        if zero {
            return Err(ConfigError::ZeroSize {
                size: size.name(),
                field: key,
            });
        }
    }
    Ok(spec)
}

impl HostConfig {
    /// Read a host config from its TOML text.
    #[expect(
        clippy::too_many_lines,
        reason = "host policy validation is kept together"
    )]
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let (raw, build) = parse_raw_config(text)?;
        validate_storage_paths(&raw)?;
        let cpu_policy = raw
            .cpus
            .policy
            .as_deref()
            .map_or(Ok(CpuPolicy::Any), |value| {
                parse_cpu_policy("cpus.policy", value)
            })?;
        let cpu_jobs = raw
            .cpus
            .jobs
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.clone(),
                    parse_cpu_policy(&format!("cpus.jobs.{name}"), value)?,
                ))
            })
            .collect::<Result<_, ConfigError>>()?;
        let (
            image_sweep_interval_secs,
            image_job_min_age_secs,
            image_prepared_min_age_secs,
            image_teardown_grace_secs,
        ) = image_sweep_durations(&raw)?;
        let (image_keep_versions, image_keep_base_versions) = raw.images.validated()?;
        let forges = raw
            .forges
            .into_iter()
            .map(|(name, table)| Ok((name.clone(), parse_forge(&name, table)?)))
            .collect::<Result<_, ConfigError>>()?;
        let tools = ToolsPolicy {
            max_size_bytes: match raw.tools.max_size {
                Some(size) => size
                    .parse::<crate::Memory>()
                    .map_err(ConfigError::BadToolsSize)?
                    .bytes(),
                None => crate::tools_volume::DEFAULT_MAX_BYTES,
            },
        };
        let mut tla_cpus = raw.cpus.tla;
        let mut general_cpus = raw.cpus.general;
        tla_cpus.sort_unstable();
        general_cpus.sort_unstable();
        check_distinct(&tla_cpus, &general_cpus)?;
        if let Some(cpus) = &raw.cpus.topology {
            let topology = crate::CpuTopology {
                cpus: cpus.clone(),
                source: crate::CpuTopologySource::HostConfig,
            };
            topology.validate("cpus.topology")?;
            let configured: std::collections::BTreeSet<_> =
                tla_cpus.iter().chain(&general_cpus).copied().collect();
            let described: std::collections::BTreeSet<_> = cpus.iter().map(|cpu| cpu.id).collect();
            if configured != described {
                return Err(ConfigError::TopologyCpuMismatch);
            }
        }
        if raw.container.borrow_tla_max_cpus as usize > tla_cpus.len() {
            return Err(ConfigError::InvalidBorrowTlaCap);
        }
        let tests_pool = Some(TestsPool {
            cpus: general_cpus.clone(),
        });

        let (total_memory_mib, reserve_memory_mib) = memory_sizes(&raw.memory)?;

        let RawSizes { small, medium, big } = raw.sizes;
        let sizes = Sizes {
            small: size_spec(Size::Small, small)?,
            medium: size_spec(Size::Medium, medium)?,
            big: size_spec(Size::Big, big)?,
        };
        let contact = contact_policy(raw.contact)?;
        let history = history_policy(raw.history)?;
        let disk = disk_policy(raw.disk)?;
        let (container_memory_cap_mib, exclusive_container_memory_cap_mib) = memory_caps(
            raw.container.memory_cap.as_deref(),
            raw.exclusive_container_memory_cap_mib,
        )?;
        Ok(Self {
            allow_privileged: raw.allow_privileged,
            recovery_parallelism: raw.recovery_parallelism,
            tla_cpus,
            general_cpus,
            topology: raw.cpus.topology,
            cpu_policy,
            cpu_mix: raw.cpus.mix,
            cpu_jobs,
            total_memory_mib,
            reserve_memory_mib,
            sizes,
            tla: raw.tla,
            contact,
            history,
            disk,
            metrics: raw.metrics,
            retention: raw.retention,
            storage: raw.storage,
            logs: raw.logs,
            tools,
            image_keep_versions,
            image_keep_base_versions,
            image_sweep_interval_secs,
            image_count_warn: raw
                .image_count_warn
                .unwrap_or_else(default_image_count_warn),
            image_inspect_batch: raw
                .image_inspect_batch
                .unwrap_or_else(default_image_inspect_batch),
            image_job_min_age_secs,
            image_prepared_min_age_secs,
            image_teardown_grace_secs,
            forges,
            manager_credential_file: raw.manager_credential_file,
            update: raw.update,
            container_memory_cap_mib,
            exclusive_container_memory_cap_mib,
            build,
            may_borrow_tla: raw.container.may_borrow_tla,
            borrow_tla_max_cpus: raw.container.borrow_tla_max_cpus,
            tests_pool,
            admit_by_history: raw.admit_by_history,
            admit_by_load: raw.admit_by_load,
            admission: raw.admission,
            lend_tla_as_pool: raw.lend_tla_as_pool,
            lend_ci_as_pool: raw.lend_ci_as_pool,
            freeze_on_overload: raw.freeze_on_overload,
            overload_freeze: raw.overload_freeze,
            critical: raw.critical,
            placement: raw.placement,
            auth: raw.auth,
        })
    }
}
