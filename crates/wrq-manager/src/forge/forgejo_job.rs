//! Turn a waiting Forgejo CI job into the one-job container job request that runs it.
//!
//! The manager keeps a private registration snapshot and sends its bytes with the launch request
//! so any pool runner can start without the settings host's credentials. The optional CA travels
//! inline. The generated config is rendered by [`CiJobRequest::config`] once
//! admission has given the job its CPU ids, and the filtering socket mount is added at start.
use crate::forgejo::{one_job_config, Reach};
use crate::forgejo_registration::Registration;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use wrq_core::{ForgejoConfig, JobId, JobKind, JobRequest};

/// Where the runner finds its config inside the container.
pub const CONFIG_TARGET: &str = "/data/config.yaml";
/// The runner's working directory, where its default `runner.file` (`.runner`) is read.
pub const DATA_DIR: &str = "/data";
const REGISTRATION_TARGET: &str = "/data/.runner";
/// Where the runner finds the Docker socket, which `DOCKER_HOST` names.
const SOCKET_TARGET: &str = "/var/run/docker.sock";
const FILTER_DIRECTORY: &str = "/run/wrq-ci";
/// The user the one-job runs as. The runner image's own user (1000) can neither read the private
/// files copied into the container nor use a daemon socket owned by root, so the one-job runs as
/// the container's root: with the daemon's socket in hand it has the daemon's power in any case,
/// and under a rootless daemon that root is the unprivileged host user.
const RUN_AS: &str = "0:0";
/// The name of the CI job in its job file, and the compose file and service that run it.
pub const JOB_NAME: &str = "ci";
/// The compose file of a CI job's tree, the only file in it.
pub const COMPOSE_FILE: &str = "compose.yml";
const SERVICE: &str = "job";
/// The directory of CAs the one-job's own process trusts, beside the system's.
const CA_DIR: &str = "/etc/home-lan-ca";
const CA_FILE: &str = "/etc/home-lan-ca/ca.crt";

pub(crate) const REGISTRATION_SNAPSHOTS: &str = "forgejo-registrations";

/// What a CI job is limited to: whole CPUs and memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CiProfile {
    /// Whole CPUs.
    pub cpus: u32,
    /// The memory limit, in MiB.
    pub memory_mib: u64,
}

impl CiProfile {
    /// The profile of a job without size labels: 4 CPUs and 8 GiB, until labels are read.
    pub const DEFAULT: Self = Self {
        cpus: 4,
        memory_mib: 8 * 1024,
    };
}

/// Return the resource profile and whether the workflow opts into load freeze.
/// Use the configured default for an omitted size dimension.
pub fn profile_for_labels<S: AsRef<str>>(
    labels: &[S],
    config: &ForgejoConfig,
) -> Result<(CiProfile, bool), String> {
    sized_labels(
        labels,
        config.job_label.as_deref(),
        [&config.cpu_values, &config.memory_values_gib],
        [config.default_cpus, config.default_memory_gib],
    )
}

pub(crate) fn sized_labels<S: AsRef<str>>(
    labels: &[S],
    job_label: Option<&str>,
    [cpu_values, memory_values]: [&[u32]; 2],
    [default_cpus, default_memory_gib]: [u32; 2],
) -> Result<(CiProfile, bool), String> {
    let mut cpu = None;
    let mut memory = None;
    let mut freeze_ready = false;
    for label in labels {
        let label = label.as_ref();
        if let Some(suffix) = label.strip_prefix(FREEZE_READY_LABEL) {
            // An existing routing label is not a workflow opt-in.
            if job_label == Some(label) {
                continue;
            }
            if !suffix.is_empty() {
                return Err(format!("malformed freeze-ready label: {label}"));
            }
            if freeze_ready {
                return Err(format!("duplicate freeze-ready label: {label}"));
            }
            freeze_ready = true;
            continue;
        }
        let (value, allowed, selected) = if let Some(value) = label.strip_prefix("cpu-") {
            (value, cpu_values, &mut cpu)
        } else if let Some(value) = label.strip_prefix("mem-") {
            (value, memory_values, &mut memory)
        } else {
            continue;
        };
        if selected.is_some() {
            return Err(format!("duplicate size label: {label}"));
        }
        let number = value
            .parse::<u32>()
            .map_err(|_error| format!("malformed size label: {label}"))?;
        if number.to_string() != value {
            return Err(format!("malformed size label: {label}"));
        }
        if !allowed.contains(&number) {
            return Err(format!("unsupported size label: {label}"));
        }
        *selected = Some(number);
    }
    Ok((
        CiProfile {
            cpus: cpu.unwrap_or(default_cpus),
            memory_mib: u64::from(memory.unwrap_or(default_memory_gib)) * 1024,
        },
        freeze_ready,
    ))
}

/// Labels offered by a registration, as data; this does not register a runner.
pub fn registration_labels(config: &ForgejoConfig) -> Vec<String> {
    config
        .cpu_values
        .iter()
        .map(|n| format!("cpu-{n}"))
        .chain(config.memory_values_gib.iter().map(|n| format!("mem-{n}")))
        .collect()
}

pub(crate) const LOW_PRIORITY_LABEL: &str = "priority-low";
pub(crate) const LOW_PRIORITY: i32 = 0;
pub(crate) const DEFAULT_CI_PRIORITY: i32 = 50;
pub(crate) const HIGH_PRIORITY_LABEL: &str = "priority-high";
pub(crate) const HIGH_PRIORITY: i32 = 200;
const FREEZE_READY_LABEL: &str = "freeze-ready";

/// Queue priority for a CI job from its labels: `priority-high` (`200`, above submitted
/// container jobs at `100`), `priority-low` (`0`), or the forge's `default`.
pub(crate) fn ci_priority(labels: &[String], default: i32) -> i32 {
    if labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case(HIGH_PRIORITY_LABEL))
    {
        HIGH_PRIORITY
    } else if labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case(LOW_PRIORITY_LABEL))
    {
        LOW_PRIORITY
    } else {
        default
    }
}

/// The labels a runner created in the Forgejo UI announces, `<label>:docker://<image>`: the
/// `job_label`, the profiles, `priority-low`, `priority-high`, and `freeze-ready` (custom
/// registrations keep their labels).
pub fn connection_labels(config: &ForgejoConfig) -> Vec<String> {
    let freeze_label = (config.job_label.as_deref() != Some(FREEZE_READY_LABEL))
        .then(|| FREEZE_READY_LABEL.to_owned());
    config
        .job_label
        .iter()
        .cloned()
        .chain(registration_labels(config))
        .chain([
            LOW_PRIORITY_LABEL.to_owned(),
            HIGH_PRIORITY_LABEL.to_owned(),
        ])
        .chain(freeze_label)
        .map(|label| format!("{label}:docker://{}", config.job_image))
        .collect()
}

/// A host path made available inside the container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// The path on the host.
    pub source: PathBuf,
    /// The path in the container.
    pub target: PathBuf,
    /// Whether the container may only read it.
    pub read_only: bool,
}

/// Redacted byte wrapper for inline registration payloads so `{:?}` never leaks secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct SecretBytes(pub(crate) Vec<u8>);

impl std::fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

stored_record! {
{
    /// A container job that runs `forgejo-runner one-job` for one waiting CI job. Its job tree
    /// holds only its compose file, and no mount is a bind of the tree.
    #[derive(Debug, Clone, PartialEq, Eq)]
}
pub struct CiJobRequest as CiJobRecord : "CiJobRequest" {
    /// The Forgejo repository whose job this is, as the job's source.
    pub repository: String,
    /// The `forgejo-runner` image.
    pub image: String,
    /// The container's command.
    pub command: Vec<String>,
    /// The container's working directory.
    pub working_dir: String,
    /// The file, where wrq runs, the generated config is written to (mode 600) before the
    /// container starts.
    pub config_file: PathBuf,
    /// Legacy registration path. Empty for a named reference, so older runners refuse it.
    pub registration_file: PathBuf,
    /// Name in the executing runner's local secret store; never the credential itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) registration_secret: Option<String>,
    /// Inline registration payload for the runner RPC, never a ledger field.
    @[serde(default, skip_serializing_if = "Option::is_none")]
    ~[serde(skip)]
    pub(crate) registration_bytes: Option<SecretBytes>,
    /// Basename of the private file in the coordinator's registration snapshot directory.
    @[serde(skip)]
    ~[serde(default, skip_serializing_if = "Option::is_none")]
    registration_snapshot: Option<String>,
    /// Inline CA certificate PEM read by the manager from `ca_file` for pool-wide delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca_cert_pem: Option<Vec<u8>>,
    /// The host paths mounted into the container: the Docker daemon's socket.
    pub mounts: Vec<Mount>,
    /// Workflow identity frozen when admission starts the job.
    #[serde(default)]
    pub(crate) workflow_id: Option<String>,
    /// The job's CPUs.
    pub cpus: u32,
    /// The job's memory limit, in MiB.
    pub memory_mib: u64,
    /// The job's priority, from its scheduling label or the host config.
    pub priority: i32,
    /// The container job's timeout: the CI cap plus the grace period.
    pub timeout: Duration,
    ci_cap_secs: u64,
    /// Whether the configured forge name qualifies admission history for this job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) scoped_history: bool,
    memory: String,
    /// What a connections registration announces; empty in a request made before it existed.
    #[serde(default)]
    labels: Vec<String>,
    /// The network the one-job joins besides its own, as an external network of its compose file.
    #[serde(default)]
    network: Option<String>,
    /// What the one-job and the containers of its task need to reach the instance.
    #[serde(default)]
    pub(crate) reach: Reach,
}
}

/// Why a request was refused. Messages carry no handle and no file content.
#[derive(Debug, thiserror::Error)]
pub enum CiRequestError {
    /// The handle is empty, starts with `-` or holds whitespace or control characters.
    #[error("the Forgejo handle is not an opaque token")]
    Handle,
    /// The profile asks for no CPU or no memory.
    #[error("a CI profile needs at least one CPU and some memory")]
    Profile,
}

/// The first 32 hex digits of a digest of the handle: it names the handle's job and config file,
/// so an opaque handle never reaches an id or a path.
fn digest(handle: &str) -> String {
    format!("{:x}", Sha256::digest(handle.as_bytes()))
        .chars()
        .take(32)
        .collect()
}

/// The id of the container job that runs `handle`: the same handle always has the same id.
pub fn ci_job_id(handle: &str) -> String {
    format!("ci-{}", digest(handle))
}

/// The request that runs `handle` of `repository` with `profile` under the host's CI settings.
pub fn ci_job_request(
    handle: &str,
    repository: &str,
    profile: CiProfile,
    config: &ForgejoConfig,
) -> Result<CiJobRequest, CiRequestError> {
    if handle.is_empty()
        || handle.starts_with('-')
        || handle.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(CiRequestError::Handle);
    }
    if profile.cpus == 0 || profile.memory_mib == 0 {
        return Err(CiRequestError::Profile);
    }
    // The handle names the job but never a path: the file is named by a digest of it.
    let config_file = PathBuf::from(&config.config_dir).join(format!("{}.yaml", digest(handle)));
    let reach = Reach::of(config);
    let mut mounts = vec![Mount {
        source: PathBuf::from(&config.docker_socket),
        target: SOCKET_TARGET.into(),
        read_only: false,
    }];
    // The runner process itself trusts the CA through a directory of CAs.
    mounts.extend(config.ca_file.iter().map(|ca| Mount {
        source: PathBuf::from(ca),
        target: PathBuf::from(CA_FILE),
        read_only: true,
    }));
    let registration_bytes =
        if config.registration_secret.is_none() && !config.registration_file.is_empty() {
            crate::forgejo_registration::Registration::read_text(std::path::Path::new(
                &config.registration_file,
            ))
            .ok()
            .map(|text| SecretBytes(text.into_bytes()))
        } else {
            None
        };
    let ca_cert_pem = config.ca_file.as_deref().and_then(read_regular_file_bytes);
    Ok(CiJobRequest {
        repository: repository.to_owned(),
        image: config.image.clone(),
        command: ["forgejo-runner", "--config", CONFIG_TARGET]
            .into_iter()
            .chain(["one-job", "--handle", handle])
            .map(str::to_owned)
            .collect(),
        working_dir: DATA_DIR.to_owned(),
        mounts,
        config_file,
        registration_file: if config.registration_secret.is_some() {
            PathBuf::new()
        } else {
            PathBuf::from(&config.registration_file)
        },
        registration_secret: config.registration_secret.clone(),
        registration_bytes,
        registration_snapshot: None,
        ca_cert_pem,
        workflow_id: None,
        cpus: profile.cpus,
        memory_mib: profile.memory_mib,
        priority: config.priority,
        timeout: Duration::from_secs(config.ci_cap_secs)
            .saturating_add(Duration::from_secs(config.grace_secs))
            .min(Duration::from_secs(u64::MAX)),
        ci_cap_secs: config.ci_cap_secs,
        scoped_history: false,
        memory: format!("{}m", profile.memory_mib),
        labels: connection_labels(config),
        network: config.network.clone(),
        reach,
    })
}

/// Add the source known at admission; containers already created cannot be relabelled.
pub(crate) fn with_source_labels(
    config: &str,
    source: Option<(&crate::ForgejoSource, &str)>,
) -> Result<String> {
    let Some((source, name)) = source else {
        return Ok(config.to_owned());
    };
    let mut value: serde_norway::Value = serde_norway::from_str(config)?;
    let options = value
        .get_mut("container")
        .and_then(|container| container.get_mut("options"))
        .context("Forgejo config has no container options")?;
    let mut text = options
        .as_str()
        .context("Forgejo options are not a string")?
        .to_owned();
    let run = source.run.map(|run| run.to_string());
    let repo_id = source.repo_id.to_string();
    for (key, value) in [
        ("wrq.source.project", Some(source.project.as_str())),
        ("wrq.source.repo_id", Some(repo_id.as_str())),
        ("wrq.source.workflow", source.workflow_id.as_deref()),
        ("wrq.source.commit", source.commit.as_deref()),
        ("wrq.source.run", run.as_deref()),
        ("wrq.name", (!name.is_empty()).then_some(name)),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            // The runner parses options as shell words, not through a shell.
            let value = if value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
            {
                value.to_owned()
            } else {
                format!("'{}'", value.replace('\'', "'\\''"))
            };
            text.push_str(" --label ");
            text.push_str(key);
            text.push('=');
            text.push_str(&value);
        }
    }
    *options = text.into();
    Ok(serde_norway::to_string(&value)?)
}

impl CiJobRequest {
    /// Commit the private snapshot before the job referencing it can be committed. A fresh name
    /// keeps a requeued handle from replacing bytes still referenced by an earlier transaction.
    /// Keep the returned guard until submission succeeds; a refusal removes the snapshot.
    pub(crate) fn freeze_registration(
        &mut self,
        root: &Path,
    ) -> Result<Option<tempfile::TempPath>> {
        let Some(bytes) = &self.registration_bytes else {
            return Ok(None);
        };
        let dir = root.join(REGISTRATION_SNAPSHOTS);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)
            .context("cannot create the Forgejo registration snapshot directory")?;
        check_snapshot_directory(&dir)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)
            .context("cannot create the Forgejo registration snapshot")?;
        file.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        file.write_all(&bytes.0)?;
        file.as_file().sync_all()?;
        File::open(&dir)?.sync_all()?;
        File::open(root)?.sync_all()?;
        let name = file
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid Forgejo registration snapshot name")?
            .to_owned();
        self.registration_snapshot = Some(name);
        self.registration_bytes = None;
        Ok(Some(file.into_temp_path()))
    }

    pub(crate) fn registration_snapshot_path(&self, root: &Path) -> Result<Option<PathBuf>> {
        let Some(name) = &self.registration_snapshot else {
            return Ok(None);
        };
        let name = Path::new(name);
        anyhow::ensure!(
            name.file_name() == Some(name.as_os_str()),
            "invalid Forgejo registration snapshot reference"
        );
        Ok(Some(root.join(REGISTRATION_SNAPSHOTS).join(name)))
    }

    /// The coordinator's snapshot path follows the input archive when its state is relocated.
    pub(crate) fn read_registration_snapshot(
        &self,
        tree: &Path,
    ) -> Result<Option<(PathBuf, String)>> {
        if self.registration_snapshot.is_none() {
            return Ok(None);
        }
        let root = tree
            .parent()
            .and_then(Path::parent)
            .context("missing coordinator root for the Forgejo registration snapshot")?;
        let Some(path) = self.registration_snapshot_path(root)? else {
            return Ok(None);
        };
        check_snapshot_directory(&root.join(REGISTRATION_SNAPSHOTS))?;
        let text = Registration::read_snapshot_text(&path)?;
        Ok(Some((path, text)))
    }

    /// Keep the RPC shape independent of the ledger's local file reference.
    pub(crate) fn load_registration_for_runner(&mut self, tree: &Path) -> Result<()> {
        if let Some((_, text)) = self.read_registration_snapshot(tree)? {
            self.registration_bytes = Some(SecretBytes(text.into_bytes()));
            self.registration_snapshot = None;
        }
        Ok(())
    }

    pub(crate) fn has_pool_registration(&self) -> bool {
        self.registration_secret.is_some()
            || self.registration_bytes.is_some()
            || self.registration_snapshot.is_some()
    }

    pub(crate) fn set_admitted_memory(&mut self, mib: u64) {
        self.memory_mib = mib;
        self.memory = format!("{mib}m");
    }

    /// The runner config for the CPU ids admission gave the job (`"0,1,2,3"`): the job and
    /// service containers it creates are pinned and limited like the job, and its own timeout is
    /// the CI cap. The network is the labelled default network of this container job; `labels` is
    /// the job's id, its runner's instance id and host, put on the containers of the task. A
    /// connections `registration` goes into the config; a `.runner` one is read from the file,
    /// and its labels are the config's `runner.labels` (the runner takes none from the file).
    pub fn config(
        &self,
        cpuset: &str,
        network: &str,
        labels: (&str, &str, &str),
        registration: Option<&Registration>,
    ) -> Result<String> {
        let connection = registration.map(|registration| (registration, self.labels.as_slice()));
        one_job_config(
            cpuset,
            &self.memory,
            self.ci_cap_secs,
            network,
            labels,
            connection,
            &self.reach,
            self.trace_claim(),
        )
    }

    fn trace_claim(&self) -> bool {
        self.image == "code.forgejo.org/forgejo/runner:13.2.0"
    }

    /// The local files copied into the container before it starts, as `(source, target)`: the
    /// config, and the registration as `.runner` unless it is in the config (`in_config`): the
    /// runner refuses both.
    pub fn files(&self, in_config: bool) -> Vec<(PathBuf, String)> {
        let mut files = vec![(self.config_file.clone(), CONFIG_TARGET.to_owned())];
        if !in_config {
            files.push((
                self.registration_file.clone(),
                REGISTRATION_TARGET.to_owned(),
            ));
        }
        files
    }

    /// The ledger's request for this job: a container job with the profile's limits.
    pub fn job_request(&self, id: JobId) -> JobRequest {
        JobRequest {
            id,
            kind: JobKind::Container,
            priority: Some(self.priority),
            cpus: Some(self.cpus),
            memory_mib: Some(self.memory_mib),
            size: None,
        }
    }

    /// The queued job's compose file. At start the runner adds the filtering socket mount.
    /// The one-job runs as container root so it can read the private files and use the socket.
    pub fn compose(&self) -> String {
        self.compose_with_filter(None, None)
    }

    /// Whether this request still depends on files that only exist on the settings host.
    /// Requests with a named or inline registration, an inline (or absent) CA cert, and a
    /// portable Docker/Podman socket can run on any host in the pool.
    pub(crate) fn requires_settings_host(&self) -> bool {
        let has_unportable_ca = self.reach.ca_file.is_some() && self.ca_cert_pem.is_none();
        let has_unportable_socket = !self.docker_socket().is_ok_and(|socket| {
            socket == std::path::Path::new(ForgejoConfig::DEFAULT_DOCKER_SOCKET)
                || socket.file_name().is_some_and(|name| name == "podman.sock")
        });
        !self.has_pool_registration() || has_unportable_ca || has_unportable_socket
    }

    /// Rewrite the CA certificate source path after the executing runner materializes
    /// `ca_cert_pem` into its own daemon-visible placement directory.
    pub(crate) fn set_ca_file_path(&mut self, host_path: &std::path::Path) {
        self.reach.ca_file = Some(host_path.display().to_string());
        if let Some(mount) = self
            .mounts
            .iter_mut()
            .find(|mount| mount.target == std::path::Path::new(CA_FILE))
        {
            mount.source = host_path.to_path_buf();
        }
    }

    pub(crate) fn docker_socket(&self) -> Result<&std::path::Path> {
        self.mounts
            .iter()
            .find(|mount| mount.target == std::path::Path::new(SOCKET_TARGET))
            .map(|mount| mount.source.as_path())
            .context("Forgejo request has no upstream Docker socket")
    }

    pub(crate) fn compose_with_filter(
        &self,
        filter: Option<&std::path::Path>,
        registration: Option<&Registration>,
    ) -> String {
        let mut volumes: Vec<_> = self
            .mounts
            .iter()
            .filter(|mount| mount.target != std::path::Path::new(SOCKET_TARGET))
            .map(|mount| {
                serde_json::json!({
                    "type": "bind",
                    "source": mount.source.display().to_string(),
                    "target": mount.target.display().to_string(),
                    "read_only": mount.read_only,
                })
            })
            .collect();
        if let Some(filter) = filter {
            volumes.push(json!({
                "type": "bind",
                "source": filter,
                "target": FILTER_DIRECTORY,
                "read_only": true,
                "bind": { "create_host_path": false },
            }));
        }
        let mut environment = Map::from_iter([(
            "DOCKER_HOST".to_owned(),
            json!(format!("unix://{FILTER_DIRECTORY}/docker.sock")),
        )]);
        if self.reach.ca_file.is_some() {
            environment.insert(
                "SSL_CERT_DIR".into(),
                json!(format!("/etc/ssl/certs:{CA_DIR}")),
            );
        }
        let mut service = Map::from_iter([
            ("image".to_owned(), json!(self.image)),
            (
                "command".to_owned(),
                json!(self.compose_command(registration)),
            ),
            ("working_dir".to_owned(), json!(self.working_dir)),
            ("user".to_owned(), json!(RUN_AS)),
            ("environment".to_owned(), Value::Object(environment)),
            ("security_opt".to_owned(), json!(["label=disable"])),
            ("volumes".to_owned(), json!(volumes)),
        ]);
        let mut compose = Map::new();
        if let Some(network) = &self.network {
            // Its own default network and one that exists already, which the project neither
            // creates nor removes.
            service.insert("networks".into(), json!(["default", network]));
            compose.insert("networks".into(), json!({ network: { "external": true } }));
        }
        if !self.reach.extra_hosts.is_empty() {
            service.insert("extra_hosts".into(), json!(self.reach.extra_hosts));
        }
        compose.insert("services".into(), json!({ SERVICE: service }));
        Value::Object(compose).to_string()
    }

    fn compose_command(&self, registration: Option<&Registration>) -> Vec<String> {
        let mut command = if self.trace_claim() {
            // Forgejo still receives workflow output. In Docker, discard its stdout mirror
            // and filter the reporter's unmasked verbose stderr before either is retained.
            // BusyBox pipefail keeps one-job's exit status; the handle stays a positional arg.
            // dumb-init signals the whole group. The shell waits for the runner and the
            // filter; only the runner should act on TERM/INT so it can finish reporting.
            let launcher = r#"set -o pipefail
trap ':' TERM INT
"$@" 2>&1 >/dev/null | (trap '' TERM INT; exec awk '
/^time="[^"]+" level=info msg="single task poller successfully fetched one task from / { claimed = 1 }
/^time="[^"]+" level=(trace|debug) / {
    if (claimed) next
    if (/^time="[^"]+" level=trace msg="single task poller asking client [^"]+ for a task"$/) fetching = 1
    else if (!fetching) next
    else if (!/^time="[^"]+" level=trace msg="(failed to fetch task: deadline exceeded|all tasks have completed)"$/ &&
             !/^time="[^"]+" level=debug msg="(single task poller received no task from [^"]+|shutdown, task fetching cancelled)"$/) {
        print "wrq: unexpected verbose output during Forgejo claim"
        fflush()
        next
    }
}
{ print; fflush() }
') >&2"#
                .replace('$', "$$");
            [
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                launcher,
                "one-job".to_owned(),
            ]
            .into_iter()
            .chain(self.command.iter().cloned())
            .collect()
        } else {
            self.command.clone()
        };
        if let Some(url) = registration
            .filter(|_| self.reach.ca_file.is_some())
            .and_then(|registration| url::Url::parse(&registration.instance).ok())
            .filter(|url| url.scheme() == "https")
        {
            // Git matches the original remote URL, not the destination of a redirect.
            // Append to Git's inherited -c settings. Compose unescapes the doubled dollars.
            command.splice(..0, [
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "export GIT_CONFIG_PARAMETERS=\"$${GIT_CONFIG_PARAMETERS:+$$GIT_CONFIG_PARAMETERS }$$1\"; shift; exec \"$$@\"".to_owned(),
                "one-job-git-ca".to_owned(),
                format!("'http.{}/.sslCAInfo={CA_FILE}'", url.origin().ascii_serialization()),
            ]);
        }
        command
    }

    /// The job file that declares this container job: its limits and timeout, and where its
    /// compose file and service are.
    pub fn job_file(&self) -> String {
        self.named_job_file(JOB_NAME)
    }

    /// Declare the workflow job under its name, quoted as a TOML key.
    pub(crate) fn named_job_file(&self, name: &str) -> String {
        let name = serde_json::to_string(name).expect("a string serializes as a TOML key");
        format!(
            "[jobs.{name}]\nkind = \"container\"\ncpus = {}\nmemory = \"{}MiB\"\ntimeout = \"{}s\"\n\
             compose = \"{COMPOSE_FILE}\"\nservice = \"{SERVICE}\"\n",
            self.cpus,
            self.memory_mib,
            self.timeout.as_secs()
        )
    }
}

pub(crate) fn check_snapshot_directory(dir: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(dir)
        .context("cannot inspect the Forgejo registration snapshot directory")?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o7777 == 0o700,
        "the Forgejo registration snapshot directory must have mode 700"
    );
    Ok(())
}

fn read_regular_file_bytes(path: &str) -> Option<Vec<u8>> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let mut file = std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
