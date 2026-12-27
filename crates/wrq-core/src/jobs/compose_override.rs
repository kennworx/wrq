//! The compose override: the second compose file wrq runs a job with. It pins each service to CPU
//! ids, limits its CPUs and memory, and labels everything the project creates with the job's id and
//! host, so cleanup can find it however the job ends (`DESIGN.md`, sections 3 and 7).
//!
//! The output is data: nothing is run here, and the base file is not rewritten. The services it
//! limits are the one the job names and every service that one needs started (see
//! [`Compose::started_by`]). They share the job's quota: each is pinned to all of the ledger's CPU
//! ids, so the kernel keeps their CPU use together within the job's CPUs, and a sidecar's declared
//! cap only lowers its own share.
//!
//! For a pool job, each service gets the pool as its cpuset and a hard CPU quota, lowered to
//! the service's declared cap if smaller. Admission counts the job's declared CPUs only once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Serialize;
use serde_norway::{Mapping, Value};

use crate::compose::{Compose, ComposeError, MountProblem};
use crate::job_file::ContainerJob;
use crate::tests_pool::TestsShare;

/// The label that holds the id of the job a container, network or volume belongs to.
pub const LABEL_JOB: &str = "wrq.job";
/// The label that holds the host the job runs on.
pub const LABEL_HOST: &str = "wrq.host";
/// The label every image, volume, network and container wrq creates carries, with the value `true`.
pub const LABEL_MANAGED: &str = "wrq.managed";
/// The label that names what created the object (`mdbook/reference/glossary.md`, "wrq labels"); a job's resources have
/// the value [`COMPONENT_JOB`].
pub const LABEL_COMPONENT: &str = "wrq.component";
/// The value of [`LABEL_COMPONENT`] for the resources of a job.
pub const COMPONENT_JOB: &str = "job";
/// The value of [`LABEL_COMPONENT`] for the containers a Forgejo one-job's runner creates for a task.
pub const COMPONENT_CI_TASK: &str = "ci-task";

/// Everything an override is made from.
#[derive(Debug, Clone, Copy)]
pub struct OverrideRequest<'a> {
    /// The job, as its job file declares it.
    pub job: &'a ContainerJob,
    /// The job's compose file, read from the job tree.
    pub compose: &'a Compose,
    /// The job's id, unique per submission.
    pub job_id: &'a str,
    /// The compose project name; the tag of an image the job builds starts with it.
    pub project_name: &'a str,
    /// The host the job runs on.
    pub host: &'a str,
    /// The CPU ids the ledger assigned: at least as many as the job's quota has CPUs, of which the lowest are used; none for a job in the
    /// tests pool.
    pub cpu_ids: &'a [u32],
    /// The job's share of the tests pool, when the ledger admitted it there instead of pinning it.
    pub tests_pool: Option<&'a TestsShare>,
    /// The arguments after `--`, appended to the job's command.
    pub args: &'a [String],
}

/// Why no override could be made.
#[derive(Debug, thiserror::Error)]
pub enum OverrideError {
    /// The compose file could not be read as far as the job needs.
    #[error(transparent)]
    Compose(#[from] ComposeError),
    /// The ledger assigned fewer CPUs than the job's quota has.
    #[error("job `{job}` asks for {needed} CPUs, and {assigned} were assigned")]
    CpuCount {
        /// The job's name.
        job: String,
        /// The CPUs the job's quota declares.
        needed: u32,
        /// The CPU ids assigned.
        assigned: usize,
    },
    /// The same CPU id twice in the assignment.
    #[error("CPU {cpu} is assigned twice")]
    DuplicateCpu {
        /// The id.
        cpu: u32,
    },
    /// The job file declares a sidecar the job does not start.
    #[error(
        "`jobs.{job}.sidecars.{service}` declares a sidecar, but starting service `{started}` does not start `{service}`"
    )]
    UnusedSidecar {
        /// The job's name.
        job: String,
        /// The sidecar.
        service: String,
        /// The job's own service.
        started: String,
    },
    /// The job file declares the job's own service as a sidecar.
    #[error(
        "`jobs.{job}.sidecars.{service}` declares the job's own service as a sidecar: it shares the job's `cpus` and `memory` already"
    )]
    SidecarIsService {
        /// The job's name.
        job: String,
        /// The service, which is both.
        service: String,
    },
    /// A started service bind-mounts a path of the job tree.
    #[error("service `{service}` bind-mounts {}, which is in the job tree: the tree is shipped as the build context, so build it into the image or use a named volume", .path.display())]
    TreeBindMount {
        /// The service.
        service: String,
        /// The host path it mounts.
        path: PathBuf,
    },
    /// Arguments after `--` and no command of the job to append them to.
    #[error("arguments were given, but job `{job}` declares no `command` to append them to")]
    ArgsWithoutCommand {
        /// The job's name.
        job: String,
    },
    /// The override could not be written as YAML.
    #[error("cannot write the override as YAML: {0}")]
    Yaml(#[from] serde_norway::Error),
}

type Labels = BTreeMap<&'static str, String>;

/// The override, as a compose file's top-level sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComposeOverride {
    services: BTreeMap<String, ServiceOverride>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    networks: BTreeMap<String, Labelled>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    volumes: BTreeMap<String, VolumeOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum VolumeOverride {
    Labelled(Labelled),
    External { external: bool, name: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ServiceOverride {
    cpuset: String,
    cpus: u32,
    mem_limit: u64,
    labels: Labels,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<Labelled>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<Vec<String>>,
    /// The service's volumes with no name, each replaced at its target by a named volume of the project.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    volumes: Vec<Mapping>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    environment: BTreeMap<&'static str, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Labelled {
    labels: Labels,
}

impl ComposeOverride {
    /// The override as the YAML text of a compose file.
    pub fn to_yaml(&self) -> Result<String, OverrideError> {
        Ok(serde_norway::to_string(self)?)
    }
}

/// Make the override of a job: each service it starts pinned to all the assigned CPU ids and limited
/// to the job's memory, or to its sidecar cap when that is lower, and every service, the default network and each network
/// and volume the project creates labelled with the job's id and host.
/// Unresolved mount sources require a runner check of the resolved Compose config before creation.
pub fn compose_override(request: &OverrideRequest<'_>) -> Result<ComposeOverride, OverrideError> {
    let OverrideRequest {
        job,
        compose,
        job_id,
        project_name,
        host,
        cpu_ids,
        tests_pool,
        args,
    } = *request;
    let started = compose.started_by(&job.service)?;
    check_services(job, compose, &started)?;
    let command = command(job, args)?;
    let mut ids = tests_pool.map_or_else(|| cpu_ids.to_vec(), |share| share.ids.clone());
    ids.sort_unstable();
    check_cpus(job, &ids, tests_pool)?;
    // A ledger that reserved more than the quota (the sum of the services, before one quota per job)
    // leaves the others idle: the job is pinned to the lowest ones, as many as its quota has. A
    // pool's ids are all kept: they are the cpuset of every job in it.
    if tests_pool.is_none() {
        ids.truncate(job.resources.cpus as usize);
    }

    let labels: Labels = BTreeMap::from([
        (LABEL_JOB, job_id.to_owned()),
        (LABEL_HOST, host.to_owned()),
        (LABEL_MANAGED, "true".to_owned()),
        (LABEL_COMPONENT, COMPONENT_JOB.to_owned()),
    ]);
    let mut services = BTreeMap::new();
    let quota = job.resources;
    for name in &started {
        let own = *name == job.service;
        let cap = job.sidecars.get(name).copied().unwrap_or_default();
        let cpus = cap.cpus.map_or(quota.cpus, |cpus| cpus.min(quota.cpus));
        services.insert(
            name.clone(),
            ServiceOverride {
                cpuset: cpuset(&ids),
                cpus,
                mem_limit: cap
                    .memory
                    .map_or(quota.memory, |memory| memory.min(quota.memory))
                    .bytes(),
                labels: labels.clone(),
                image: (compose.builds(name) && !compose.names_image(name))
                    .then(|| format!("{project_name}-{name}:built")),
                build: compose.builds(name).then(|| Labelled {
                    labels: BTreeMap::from([
                        ("wrq.image.job", job_id.to_owned()),
                        ("wrq.image.host", host.to_owned()),
                        (LABEL_MANAGED, "true".to_owned()),
                        (LABEL_COMPONENT, COMPONENT_JOB.to_owned()),
                    ]),
                }),
                command: own.then(|| command.clone()).flatten(),
                volumes: if job.tools {
                    vec![crate::tools_volume::compose_mount()]
                } else {
                    Vec::new()
                },
                environment: if job.tools {
                    crate::tools_volume::environment(job.tools_max_bytes)
                } else {
                    BTreeMap::new()
                },
            },
        );
    }
    let (networks, mut volumes) = label_project(compose, &started, &labels, &mut services);
    if job.tools {
        volumes.insert(
            crate::tools_volume::NAME.to_owned(),
            VolumeOverride::External {
                external: true,
                name: crate::tools_volume::NAME,
            },
        );
    }
    Ok(ComposeOverride {
        services,
        networks,
        volumes,
    })
}

/// The job's services must match the declaration. Reject literal tree binds here; the runner
/// checks unresolved sources after Compose interpolation.
fn check_services(
    job: &ContainerJob,
    compose: &Compose,
    started: &BTreeSet<String>,
) -> Result<(), OverrideError> {
    if job.sidecars.contains_key(&job.service) {
        return Err(OverrideError::SidecarIsService {
            job: job.name.clone(),
            service: job.service.clone(),
        });
    }
    if let Some(sidecar) = job
        .sidecars
        .keys()
        .find(|sidecar| !started.contains(*sidecar))
    {
        return Err(OverrideError::UnusedSidecar {
            job: job.name.clone(),
            service: sidecar.clone(),
            started: job.service.clone(),
        });
    }
    match compose.mount_problem(started) {
        None | Some((_, MountProblem::Unresolved(_))) => Ok(()),
        Some((service, MountProblem::InTree(path))) => Err(OverrideError::TreeBindMount {
            service: service.to_owned(),
            path,
        }),
    }
}

/// What the project creates besides its containers, labelled: its networks and its volumes. A volume
/// with no name, which nothing could label, is replaced in its service by a named one of the project.
fn label_project(
    compose: &Compose,
    started: &BTreeSet<String>,
    labels: &Labels,
    services: &mut BTreeMap<String, ServiceOverride>,
) -> (BTreeMap<String, Labelled>, BTreeMap<String, VolumeOverride>) {
    let labelled = |name: &str| {
        (
            name.to_owned(),
            Labelled {
                labels: labels.clone(),
            },
        )
    };
    let mut volumes = BTreeMap::new();
    let mut next: BTreeMap<&str, usize> = BTreeMap::new();
    for anonymous in compose.anonymous_mounts(started) {
        // The first number that no volume of the file or of this override has as its name.
        let counter = next.entry(anonymous.service).or_default();
        let name = loop {
            let name = format!("wrq-anon-{}-{counter}", anonymous.service);
            *counter += 1;
            if !compose.declares_volume(&name) && !volumes.contains_key(&name) {
                break name;
            }
        };
        let mut mount = anonymous.mount.clone();
        mount.insert(Value::from("type"), Value::from("volume"));
        mount.insert(Value::from("source"), Value::from(name.as_str()));
        if let Some(service) = services.get_mut(anonymous.service) {
            service.volumes.push(mount);
        }
        let (name, labels) = labelled(&name);
        volumes.insert(name, VolumeOverride::Labelled(labels));
    }
    volumes.extend(compose.created_volumes().iter().map(|name| {
        let (name, labels) = labelled(name);
        (name, VolumeOverride::Labelled(labels))
    }));
    let networks = compose
        .labelled_networks()
        .into_iter()
        .map(labelled)
        .collect();
    (networks, volumes)
}

/// The job's command with `args` appended; none when the job has no command and nothing is appended.
fn command(job: &ContainerJob, args: &[String]) -> Result<Option<Vec<String>>, OverrideError> {
    match (job.command.is_empty(), args.is_empty()) {
        (true, true) => Ok(None),
        (true, false) => Err(OverrideError::ArgsWithoutCommand {
            job: job.name.clone(),
        }),
        (false, _) => Ok(Some(job.command.iter().chain(args).cloned().collect())),
    }
}

/// `ids`, sorted, must be at least as many as the job's quota has CPUs, with no id twice. A pool's
/// share must be of as many CPUs as the quota has.
fn check_cpus(
    job: &ContainerJob,
    ids: &[u32],
    tests_pool: Option<&TestsShare>,
) -> Result<(), OverrideError> {
    let needed = job.resources.cpus;
    if let Some(share) = tests_pool {
        return if share.cpus == needed {
            Ok(())
        } else {
            Err(OverrideError::CpuCount {
                job: job.name.clone(),
                needed,
                assigned: share.cpus as usize,
            })
        };
    }
    if u32::try_from(ids.len()).is_ok_and(|assigned| assigned < needed) {
        return Err(OverrideError::CpuCount {
            job: job.name.clone(),
            needed,
            assigned: ids.len(),
        });
    }
    match ids.windows(2).find(|pair| pair.first() == pair.get(1)) {
        Some(pair) => Err(OverrideError::DuplicateCpu {
            cpu: pair.first().copied().unwrap_or_default(),
        }),
        None => Ok(()),
    }
}

/// Sorted, distinct ids as a `cpuset`: runs of consecutive ids as `first-last`, joined by commas.
fn cpuset(ids: &[u32]) -> String {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &id in ids {
        match ranges.last_mut() {
            Some((_, last)) if *last + 1 == id => *last = id,
            _ => ranges.push((id, id)),
        }
    }
    ranges
        .iter()
        .map(|&(first, last)| {
            if first == last {
                first.to_string()
            } else {
                format!("{first}-{last}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}
