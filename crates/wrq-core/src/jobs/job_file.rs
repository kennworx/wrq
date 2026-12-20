//! The job file: `.wrq.toml`, found from the working directory, listing a project's named jobs.
//!
//! ```toml
//! [jobs.gate]
//! kind = "container"
//! cpus = 8                          # the job's quota: all its containers share it
//! memory = "16g"
//! timeout = "45m"                   # required; a host cap clamps it
//! priority = 50                     # optional; a default by kind applies without it
//! compose = "docker.compose/ci.yml" # relative to the job tree root, the directory the client ships
//! service = "job"
//! command = ["gate"]                # `wrq run gate -- more` appends `more`
//! volumes = ["cargo-registry"]      # the persistent named volumes wrq creates before the job
//! outputs = ["tmp/report.xml"]      # copied out when the job ends
//! env = { TAG = "v1", RUN = "${WRQ_JOB_ID}" } # Compose interpolation, not container env
//!
//! [jobs.gate.sidecars.db]           # every other service the job starts; it needs no fields
//! memory = "4g"                     # optional: a cap inside the job's quota, never an addition
//! ```
//!
//! A job declares one quota (`cpus`, `memory`, `timeout`) and all its services share it
//! (`DESIGN.md`, section 3). Parsing a new job file refuses a sidecar `cpus` or `memory` cap
//! above the job's corresponding declaration. A job file also declares TLA jobs, submitted
//! separately from foreground container jobs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::job_file_units::{Memory, Timeout};

/// The name of the job file wrq looks for.
pub const JOB_FILE_NAME: &str = ".wrq.toml";

/// Find the default job file: the one in `start` or in the nearest parent of it, up to `git_root`
/// and no further. `is_file` says whether a path is a file, so the walk needs no disk to be tested.
pub fn find_job_file(
    start: &Path,
    git_root: &Path,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    start
        .ancestors()
        .take_while(|dir| dir.starts_with(git_root))
        .map(|dir| dir.join(JOB_FILE_NAME))
        .find(|candidate| is_file(candidate))
}

/// A job's kind: how it becomes a container job (`DESIGN.md`, section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A compose project wrq runs and limits.
    Container,
    /// A TLA+ model check.
    Tla,
    /// A Quint model check.
    Quint,
}

impl Kind {
    /// The kind as the job file spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Tla => "tla",
            Self::Quint => "quint",
        }
    }
}

/// CPUs and memory: what one service of a job is limited to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    /// Whole CPUs, each one a CPU id the job is pinned to.
    pub cpus: u32,
    /// The memory limit.
    pub memory: Memory,
}

/// What a sidecar may declare: a cap, per field, inside the job's quota. A sidecar that declares
/// nothing shares the whole quota.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SidecarCap {
    /// The most CPUs the sidecar may use, of the job's.
    pub cpus: Option<u32>,
    /// The most memory the sidecar may hold, of the job's.
    pub memory: Option<Memory>,
}

/// A container job as its job file declares it, checked: every required field is there.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent job-file policy options"
)]
pub struct ContainerJob {
    /// Supported host platforms; absent means the pool's sole platform.
    pub platforms: Option<Vec<String>>,
    /// The job's name in the job file.
    pub name: String,
    /// The job's priority, when it sets one; the default by kind is the ledger's.
    pub priority: Option<u32>,
    /// The timeout as declared, before a host cap clamps it ([`ContainerJob::timeout_under`]).
    pub timeout: Duration,
    /// The job's quota: the CPUs and memory that [`ContainerJob::service`] and every sidecar share.
    pub resources: Resources,
    /// The compose file, relative to the job tree root.
    pub compose: PathBuf,
    /// The service of the compose file that is the job; the others it starts are sidecars.
    pub service: String,
    /// The job's command, to which the arguments after `--` are appended; empty means the service's own.
    pub command: Vec<String>,
    /// The cap each declared sidecar sets inside the quota, by service name.
    pub sidecars: BTreeMap<String, SidecarCap>,
    /// Services whose job-file tables explicitly permit Compose privilege.
    pub privileged_services: BTreeSet<String>,
    /// Whether the submitter opts into automatic freezing.
    pub freeze: bool,
    /// Opt in to rerunning a fenced attempt after placement loss.
    pub rerun_on_loss: bool,
    /// Whether disposable per-attempt volumes may use host scratch storage.
    pub scratch: bool,
    /// The base image declaration used by the main service, if any.
    pub image: Option<JobImage>,
    /// Whether the job mounts the shared tools volume.
    pub tools: bool,
    /// Host tools cap applied at admission, in bytes; defaults before admission.
    pub tools_max_bytes: u64,
    /// The persistent named volumes the job declares.
    pub volumes: Vec<String>,
    /// The output files, relative to the job's working directory, copied out when the job ends.
    pub outputs: Vec<PathBuf>,
    /// Variables for every Compose call of this job; values are not logged.
    pub env: crate::JobEnv,
}

impl ContainerJob {
    /// The job as a host that caps container memory at `cap` runs it, or `None` when its quota is
    /// within the cap: the quota's memory becomes `cap`.
    pub fn capped_to(&self, cap: Memory) -> Option<Self> {
        if self.resources.memory.bytes() <= cap.bytes() {
            return None;
        }
        let mut capped = self.clone();
        capped.resources.memory = cap;
        Some(capped)
    }

    /// The timeout the job runs under: its own, or `host_cap` when that is shorter.
    pub fn timeout_under(&self, host_cap: Duration) -> Duration {
        self.timeout.min(host_cap)
    }
}

/// A waiting container job's declared memory and additional tmpfs reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySplit {
    /// Declared memory in MiB, excluding tmpfs.
    pub memory_mib: u64,
    /// Tmpfs reservation in MiB.
    pub tmpfs_mib: u64,
}

impl MemorySplit {
    /// Total memory charged to the host, in MiB.
    #[must_use]
    pub fn total_mib(self) -> u64 {
        self.memory_mib.saturating_add(self.tmpfs_mib)
    }
}

impl std::fmt::Display for MemorySplit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} MiB ({} MiB + {} MiB tmpfs)",
            self.total_mib(),
            self.memory_mib,
            self.tmpfs_mib
        )
    }
}

/// A container job whose declared memory a host's container cap lowered: what it declared and what
/// it runs with, in MiB. It is shown in words wherever the job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCap {
    /// The memory the job declared as its quota.
    pub declared_mib: u64,
    /// The memory the job runs with: the cap.
    pub cap_mib: u64,
    /// Whether the exclusive-CPU cap applied; absent on older status replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusive_cpu: Option<bool>,
    /// The lower quota available if a waiting job gets a tests pool share instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_alternative_mib: Option<u64>,
}

impl MemoryCap {
    fn label(self) -> &'static str {
        if self.exclusive_cpu == Some(true) {
            "exclusive-CPU cap"
        } else {
            "container cap"
        }
    }

    /// The memory text of a cap's words: `22 GiB`, `1.5 GiB`, or `512 MiB` below one GiB.
    pub fn words(mib: u64) -> String {
        match (mib / 1024, mib % 1024) {
            (0, _) => format!("{mib} MiB"),
            (gib, 0) => format!("{gib} GiB"),
            (gib, rest) => format!("{gib}.{} GiB", rest * 10 / 1024),
        }
    }

    /// What lowered the job's quota, in words: `capped from 22 GiB by the host's container cap of 8 GiB`.
    pub fn cap_note(&self) -> String {
        format!(
            "capped from {} by the host's {} of {}",
            Self::words(self.declared_mib),
            self.label(),
            Self::words(self.cap_mib)
        )
    }

    /// Why a job that ended out of memory was killed, naming the cap.
    pub fn oom_reason(&self) -> String {
        format!("killed at its memory limit; {}", self.cap_note())
    }
}

impl std::fmt::Display for MemoryCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(pool) = self.pool_alternative_mib {
            return write!(
                f,
                "declared {}; tests pool quota {} (container cap) or exclusive quota {}{}",
                Self::words(self.declared_mib),
                Self::words(pool),
                Self::words(self.cap_mib),
                if self.cap_mib < self.declared_mib {
                    " (exclusive-CPU cap)"
                } else {
                    ""
                }
            );
        }
        write!(
            f,
            "declared {}, capped to {}",
            Self::words(self.declared_mib),
            Self::words(self.cap_mib)
        )?;
        if self.exclusive_cpu.is_some() {
            write!(f, " ({})", self.label())?;
        }
        Ok(())
    }
}

/// Why a job file, or a job in it, was refused.
#[derive(Debug, thiserror::Error)]
pub enum JobFileError {
    /// Invalid environment declaration; values are omitted.
    #[error("job `{job}` env: {reason}")]
    Environment {
        /// Job name.
        job: String,
        /// Invalid name or shape, without values.
        reason: String,
    },
    /// Invalid TLA declaration.
    #[error("job `{job}`: {reason}")]
    Tla {
        /// Job name.
        job: String,
        /// Invalid field or option.
        reason: String,
    },
    /// A TLA configuration uses an option unsupported by the selected engine.
    #[error(
        "job `{job}` cfg `{cfg}`: `{field}` is not supported with engine = \"{engine}\" (use engine = \"{suggestion}\")"
    )]
    UnsupportedEngine {
        /// Job name.
        job: String,
        /// Configuration name.
        cfg: String,
        /// Unsupported field name.
        field: &'static str,
        /// Selected engine name.
        engine: &'static str,
        /// Suggested engine name.
        suggestion: &'static str,
    },
    /// The file is not TOML, or not shaped like a job file.
    #[error("the job file is invalid: {0}{hint}", hint = unknown_field_hint(.0, "\n"))]
    Invalid(String),
    /// A job's table is not shaped like a job.
    // A formatted TOML error already ends with a newline, after any field path.
    #[error("job `{job}`: {source}{}", unknown_field_hint(.source.message(), ""))]
    Job {
        /// The job's name.
        job: String,
        /// What is wrong with it.
        source: toml::de::Error,
    },
    /// A required field is missing.
    #[error("`{field}` is missing: a container job declares cpus, memory and a timeout, and names its compose file and service")]
    MissingField {
        /// The field's path in the file, such as `jobs.gate.cpus`.
        field: String,
    },
    /// A job or a sidecar's cap asks for no CPU.
    #[error("`{field}` must be at least 1")]
    ZeroCpus {
        /// The field's path in the file.
        field: String,
    },
    /// A sidecar is the job's own service.
    #[error("`jobs.{job}.sidecars.{service}` declares the job's own service as a sidecar: it shares the job's `cpus` and `memory` already")]
    SidecarIsService {
        /// The job's name.
        job: String,
        /// The service, which is both.
        service: String,
    },
    /// A sidecar cap exceeds the job's declared quota for the same resource.
    #[error("`{sidecar}.{field}` ({cap}) exceeds the job's `{field}` ({quota})")]
    SidecarCapAboveQuota {
        /// The sidecar table's path in the job file.
        sidecar: String,
        /// The resource field, as the file spells it.
        field: &'static str,
        /// The sidecar's cap, with units for memory.
        cap: String,
        /// The job's quota for that resource, in the same units.
        quota: String,
    },
    /// The job is of a kind that is not built yet.
    #[error("job `{job}` is a {kind} job, and only container jobs can be run so far")]
    UnsupportedKind {
        /// The job's name.
        job: String,
        /// The kind, as the file spells it.
        kind: &'static str,
    },
    /// The file has no job of that name.
    #[error("no job `{name}` in the job file; it has: {}", .known.join(", "))]
    UnknownJob {
        /// The name asked for.
        name: String,
        /// The names the file does list.
        known: Vec<String>,
    },
}

fn unknown_field_hint(message: &str, separator: &str) -> String {
    // TOML exposes Serde's diagnostic text, not a structured unknown-field error.
    if message.starts_with("unknown field `") {
        format!(
            "{separator}Check the spelling, or update your wrq client if the field is newer \
             (`wrq self-update` where supported, or build from `main`)."
        )
    } else {
        String::new()
    }
}

/// A named base image declared in a job file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobImage {
    /// Local image repository name, without a registry or tag.
    pub name: String,
    /// Path to the Dockerfile from the root of the job tree.
    pub dockerfile: PathBuf,
}

/// A job file, parsed and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFile {
    jobs: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Container(Box<ContainerJob>),
    Tla(Box<crate::TlaJob>),
    Quint(Box<crate::QuintJob>),
}

impl JobFile {
    /// Parse new input and check every declaration, whichever job was asked for.
    /// Missing container resources or oversized sidecar caps are refused with the field named.
    pub fn parse(text: &str) -> Result<Self, JobFileError> {
        let file = Self::parse_saved(text)?;
        for entry in file.jobs.values() {
            if let Entry::Container(job) = entry {
                for (service, cap) in &job.sidecars {
                    check_sidecar_cap(job, service, *cap)?;
                }
            }
        }
        Ok(file)
    }

    /// Reparse a previously accepted declaration. Older versions allowed oversized sidecar caps,
    /// which the Compose override still clamps. Use [`Self::parse`] for new input.
    pub fn parse_saved(text: &str) -> Result<Self, JobFileError> {
        // A TOML source excerpt could include environment values.
        let raw: RawFile = toml::from_str(text)
            .map_err(|error: toml::de::Error| JobFileError::Invalid(error.message().to_owned()))?;
        for (name, image) in &raw.images {
            validate_image(name, &image.dockerfile)?;
        }
        let jobs = raw
            .jobs
            .into_iter()
            .map(|(name, table)| entry(&name, table, &raw.images).map(|entry| (name, entry)))
            .collect::<Result<_, _>>()?;
        Ok(Self { jobs })
    }

    /// The container job called `name`.
    pub fn job(&self, name: &str) -> Result<&ContainerJob, JobFileError> {
        match self.jobs.get(name) {
            Some(Entry::Container(job)) => Ok(job),
            Some(Entry::Tla(_)) => Err(JobFileError::UnsupportedKind {
                job: name.to_owned(),
                kind: "tla",
            }),
            Some(Entry::Quint(_)) => Err(JobFileError::UnsupportedKind {
                job: name.to_owned(),
                kind: "quint",
            }),
            None => Err(JobFileError::UnknownJob {
                name: name.to_owned(),
                known: self.jobs.keys().cloned().collect(),
            }),
        }
    }

    /// Whether the named job opts in to a rerun after fenced placement loss.
    pub fn rerun_on_loss(&self, name: &str) -> Result<bool, JobFileError> {
        Ok(match self.entry(name)? {
            Entry::Container(job) => job.rerun_on_loss,
            Entry::Tla(job) => job.rerun_on_loss,
            Entry::Quint(job) => job.rerun_on_loss,
        })
    }

    /// Remove coordinator-only rerun declarations before sending TOML to strict older parsers.
    /// The selected job's opt-in travels separately. A file without the field is left intact.
    pub fn legacy_text(text: &str) -> Result<std::borrow::Cow<'_, str>, JobFileError> {
        if !text.contains("rerun_on_loss") && !text.contains('\\') {
            return Ok(text.into());
        }
        let mut table: toml::Table = toml::from_str(text)
            .map_err(|error: toml::de::Error| JobFileError::Invalid(error.message().to_owned()))?;
        let mut removed = false;
        if let Some(jobs) = table.get_mut("jobs").and_then(toml::Value::as_table_mut) {
            for job in jobs.iter_mut().filter_map(|(_, job)| job.as_table_mut()) {
                removed |= job.remove("rerun_on_loss").is_some();
            }
        }
        Ok(if removed {
            table.to_string().into()
        } else {
            text.into()
        })
    }

    /// The kind of a named job, without asking for container-only fields.
    pub fn kind(&self, name: &str) -> Result<Kind, JobFileError> {
        Ok(match self.entry(name)? {
            Entry::Container(_) => Kind::Container,
            Entry::Tla(_) => Kind::Tla,
            Entry::Quint(_) => Kind::Quint,
        })
    }

    fn entry(&self, name: &str) -> Result<&Entry, JobFileError> {
        self.jobs.get(name).ok_or_else(|| JobFileError::UnknownJob {
            name: name.to_owned(),
            known: self.jobs.keys().cloned().collect(),
        })
    }

    /// The TLA declaration of a named job; None for another kind.
    pub fn tla(&self, name: &str) -> Result<Option<&crate::TlaJob>, JobFileError> {
        self.kind(name)?;
        Ok(match self.jobs.get(name) {
            Some(Entry::Tla(job)) => Some(job),
            _ => None,
        })
    }

    /// The Quint declaration of a named job; None for another kind.
    pub fn quint(&self, name: &str) -> Result<Option<&crate::QuintJob>, JobFileError> {
        self.kind(name)?;
        Ok(match self.jobs.get(name) {
            Some(Entry::Quint(job)) => Some(job),
            _ => None,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    jobs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    images: BTreeMap<String, RawImage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawImage {
    dockerfile: PathBuf,
}

fn validate_image(name: &str, dockerfile: &std::path::Path) -> Result<(), JobFileError> {
    use std::path::Component::{CurDir, Normal};
    if name == "wrq-job"
        || name.len() > 245
        || name.split(['.', '_', '-']).any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    {
        return Err(JobFileError::Invalid(format!(
            "invalid image name `{name}`"
        )));
    }
    if !dockerfile
        .components()
        .any(|part| matches!(part, Normal(_)))
        || !dockerfile
            .components()
            .all(|part| matches!(part, CurDir | Normal(_)))
    {
        return Err(JobFileError::Invalid(format!(
            "images.{name}.dockerfile must name a file within the job tree"
        )));
    }
    Ok(())
}

/// Only the kind of a job, read first because the other fields depend on it.
#[derive(Deserialize)]
struct Probe {
    kind: Option<Kind>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawJob {
    platforms: Option<Vec<String>>,
    #[serde(rename = "kind")]
    _kind: Kind,
    cpus: Option<u32>,
    memory: Option<Memory>,
    timeout: Option<Timeout>,
    priority: Option<u32>,
    compose: Option<PathBuf>,
    service: Option<String>,
    #[serde(default)]
    privileged: bool,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    sidecars: BTreeMap<String, RawSidecar>,
    #[serde(default)]
    volumes: Vec<String>,
    #[serde(default)]
    freeze: bool,
    #[serde(default)]
    rerun_on_loss: bool,
    #[serde(default = "default_scratch")]
    scratch: bool,
    #[serde(default)]
    tools: bool,
    image: Option<String>,
    #[serde(default)]
    outputs: Vec<PathBuf>,
    env: Option<toml::Value>,
}

fn default_scratch() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSidecar {
    cpus: Option<u32>,
    memory: Option<Memory>,
    #[serde(default)]
    privileged: bool,
}

fn entry(
    name: &str,
    table: toml::Value,
    images: &BTreeMap<String, RawImage>,
) -> Result<Entry, JobFileError> {
    let at = |source| JobFileError::Job {
        job: name.to_owned(),
        source,
    };
    let kind = table.clone().try_into::<Probe>().map_err(at)?.kind;
    match kind {
        None => Err(missing(&format!("jobs.{name}"), "kind")),
        Some(Kind::Container) => {
            let raw: RawJob = table.try_into().map_err(at)?;
            container_job(name, raw, images).map(|job| Entry::Container(Box::new(job)))
        }
        Some(Kind::Tla) => {
            let mut job: crate::TlaJob = table.try_into().map_err(at)?;
            job.validate().map_err(|error| match error {
                crate::tla::TlaValidateError::Invalid(reason) => JobFileError::Tla {
                    job: name.to_owned(),
                    reason,
                },
                crate::tla::TlaValidateError::UnsupportedEngine {
                    cfg,
                    field,
                    engine,
                    suggestion,
                } => JobFileError::UnsupportedEngine {
                    job: name.to_owned(),
                    cfg,
                    field,
                    engine,
                    suggestion,
                },
            })?;
            Ok(Entry::Tla(Box::new(job)))
        }
        Some(Kind::Quint) => {
            let mut job: crate::QuintJob = table.try_into().map_err(at)?;
            job.validate().map_err(|reason| JobFileError::Tla {
                job: name.to_owned(),
                reason,
            })?;
            Ok(Entry::Quint(Box::new(job)))
        }
    }
}

fn container_job(
    name: &str,
    raw: RawJob,
    images: &BTreeMap<String, RawImage>,
) -> Result<ContainerJob, JobFileError> {
    let env = raw
        .env
        .as_ref()
        .map(crate::JobEnv::parse)
        .transpose()
        .map_err(|reason| JobFileError::Environment {
            job: name.to_owned(),
            reason,
        })?
        .unwrap_or_default();
    let at = format!("jobs.{name}");
    let own = declared(&at, raw.cpus, raw.memory)?;
    let timeout = raw.timeout.ok_or_else(|| missing(&at, "timeout"))?;
    let compose = raw.compose.ok_or_else(|| missing(&at, "compose"))?;
    let service = raw.service.ok_or_else(|| missing(&at, "service"))?;
    let mut privileged_services: BTreeSet<String> = raw
        .sidecars
        .iter()
        .filter(|(_, sidecar)| sidecar.privileged)
        .map(|(name, _)| name.clone())
        .collect();
    if raw.privileged {
        privileged_services.insert(service.clone());
    }
    let sidecars: BTreeMap<String, SidecarCap> = raw
        .sidecars
        .into_iter()
        .map(|(sidecar, raw)| {
            check_cpus(&format!("{at}.sidecars.{sidecar}"), raw.cpus).map(|cpus| {
                let cap = SidecarCap {
                    cpus,
                    memory: raw.memory,
                };
                (sidecar, cap)
            })
        })
        .collect::<Result<_, _>>()?;
    if sidecars.contains_key(&service) {
        return Err(JobFileError::SidecarIsService {
            job: name.to_owned(),
            service,
        });
    }
    Ok(ContainerJob {
        platforms: raw.platforms,
        name: name.to_owned(),
        priority: raw.priority,
        timeout: timeout.duration(),
        resources: own,
        compose,
        service,
        command: raw.command,
        sidecars,
        privileged_services,
        freeze: raw.freeze,
        rerun_on_loss: raw.rerun_on_loss,
        scratch: raw.scratch,
        image: raw
            .image
            .map(|image| {
                let declared = images.get(&image).ok_or_else(|| {
                    JobFileError::Invalid(format!(
                        "jobs.{name}.image names unknown image `{image}`"
                    ))
                })?;
                Ok(JobImage {
                    name: image,
                    dockerfile: declared.dockerfile.clone(),
                })
            })
            .transpose()?,
        tools: raw.tools,
        tools_max_bytes: crate::tools_volume::DEFAULT_MAX_BYTES,
        volumes: raw.volumes,
        outputs: raw.outputs,
        env,
    })
}

/// A sidecar cap in new input may be at most the corresponding part of the job's quota.
fn check_sidecar_cap(
    job: &ContainerJob,
    service: &str,
    cap: SidecarCap,
) -> Result<(), JobFileError> {
    let own = job.resources;
    let exceeds = |field, cap, quota| JobFileError::SidecarCapAboveQuota {
        sidecar: format!("jobs.{}.sidecars.{service}", job.name),
        field,
        cap,
        quota,
    };
    if let Some(cpus) = cap.cpus.filter(|&cpus| cpus > own.cpus) {
        return Err(exceeds("cpus", cpus.to_string(), own.cpus.to_string()));
    }
    if let Some(memory) = cap.memory.filter(|&memory| memory > own.memory) {
        return Err(exceeds(
            "memory",
            format!("{} bytes", memory.bytes()),
            format!("{} bytes", own.memory.bytes()),
        ));
    }
    Ok(())
}

/// The job's quota under the table at `at`: both fields required and the CPUs at least one.
fn declared(
    at: &str,
    cpus: Option<u32>,
    memory: Option<Memory>,
) -> Result<Resources, JobFileError> {
    let cpus = check_cpus(at, cpus)?.ok_or_else(|| missing(at, "cpus"))?;
    let memory = memory.ok_or_else(|| missing(at, "memory"))?;
    Ok(Resources { cpus, memory })
}

/// `cpus` as declared under the table at `at`, which may be absent but not zero.
fn check_cpus(at: &str, cpus: Option<u32>) -> Result<Option<u32>, JobFileError> {
    match cpus {
        Some(0) => Err(JobFileError::ZeroCpus {
            field: format!("{at}.cpus"),
        }),
        cpus => Ok(cpus),
    }
}

fn missing(at: &str, field: &str) -> JobFileError {
    JobFileError::MissingField {
        field: format!("{at}.{field}"),
    }
}
