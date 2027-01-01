//! The manager reuses a project registration and records a distinct system ID per launch.
//! Each isolated listener gets a private GitLab Runner config and handles at most one build.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use wrq_core::{Admission, GitlabConfig, JobId, JobKind, JobRequest};
use wrq_runner::{Attempt, Outcome, Phase, RunRequest, Runner};

use crate::{
    forge::{bootstrap, gitlab_registry},
    forge_adapter::StartFence,
    forgejo_job::{ci_job_id, ci_priority, COMPOSE_FILE, DEFAULT_CI_PRIORITY, JOB_NAME},
    github_launch::resolve_docker_socket_with,
    gitlab::api as gitlab_api,
    Job,
};

const FILTER_DIRECTORY: &str = "/run/wrq-ci";
const CONFIG_TARGET: &str = "/tmp/wrq-gitlab.toml";
const SYSTEM_ID_TARGET: &str = "/tmp/.runner_system_id";
const CA_FILE_TARGET: &str = "/etc/home-lan-ca/ca.crt";
const SERVICE: &str = "job";
const BOOTSTRAP: &str = "exec gitlab-runner run-single \
    --config /tmp/wrq-gitlab.toml --runner wrq --wait-timeout 60 --max-builds 1";
const OUTCOME_ATTEMPTS: usize = 3;
#[cfg(not(test))]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_secs(2);
#[cfg(test)]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_millis(5);

/// Persisted, secret-free launch parameters for one GitLab CI job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitlabCiRequest {
    /// GitLab REST API v4 base URL (no trailing slash).
    pub(crate) api_url: String,
    /// Path to the GitLab API token file (never the secret contents).
    pub(crate) token_file: PathBuf,
    /// Only populated on the execution copy, never in the ledger.
    #[serde(skip)]
    pub(crate) bootstrap: Option<crate::forgejo_job::SecretBytes>,
    /// Named forge table in `HostConfig::forges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) forge_name: Option<String>,
    /// Project path in `namespace/name` form.
    pub(crate) project: String,
    /// GitLab's numeric project ID (used for `POST /user/runners`).
    pub(crate) project_id: u64,
    /// GitLab's numeric job ID.
    pub(crate) job_id: u64,
    /// GitLab's numeric pipeline ID.
    pub(crate) pipeline_id: u64,
    /// Exact validated runner tags offered to `POST /user/runners`.
    pub(crate) labels: Vec<String>,
    /// Admitted whole CPUs.
    pub(crate) cpus: u32,
    /// Admitted memory limit in MiB.
    pub(crate) memory_mib: u64,
    /// Container image providing `gitlab-runner`.
    pub(crate) image: String,
    /// Default job image for `gitlab-runner`'s Docker executor.
    pub(crate) default_job_image: String,
    /// Optional extra container network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) network: Option<String>,
    /// Optional `host:ip` entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) extra_hosts: Vec<String>,
    /// Optional host CA certificate path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca_file: Option<String>,
    /// Allowed named volumes for pipeline containers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) valid_volumes: Vec<String>,
    /// Maximum job run time in seconds.
    pub(crate) ci_cap_secs: u64,
    /// Extra seconds after `ci_cap_secs` before wrq stops the runner container.
    pub(crate) grace_secs: u64,
    /// Queue priority (`0` when `priority-low` is requested, else `50`).
    pub(crate) priority: i32,
}

impl GitlabCiRequest {
    /// Build a secret-free launch request from a validated GitLab config and pending job.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_waiting(
        config: &GitlabConfig,
        project: &str,
        project_id: u64,
        job_id: u64,
        pipeline_id: u64,
        labels: Vec<String>,
        cpus: u32,
        memory_mib: u64,
    ) -> Result<Self> {
        anyhow::ensure!(project_id > 0, "GitLab job is missing numeric project_id");
        let priority = ci_priority(&labels, DEFAULT_CI_PRIORITY);
        Ok(Self {
            api_url: config.api_url.clone(),
            token_file: config.token_file.clone(),
            bootstrap: None,
            forge_name: None,
            project: project.to_owned(),
            project_id,
            job_id,
            pipeline_id,
            labels,
            cpus,
            memory_mib,
            image: config.image.clone(),
            default_job_image: config.default_job_image.clone(),
            network: config.network.clone(),
            extra_hosts: config.extra_hosts.clone(),
            ca_file: config.ca_file.clone(),
            valid_volumes: config.valid_volumes.clone(),
            ci_cap_secs: config.ci_cap_secs,
            grace_secs: config.grace_secs,
            priority,
        })
    }

    /// Disjoint wrq job ID for this GitLab CI job.
    pub(crate) fn wrq_id(job_id: u64) -> String {
        ci_job_id(&format!("gitlab:{job_id}"))
    }

    /// Base GitLab instance URL derived from `api_url` (strips trailing `/api/v4`).
    pub(crate) fn instance_url(&self) -> &str {
        let trimmed = self.api_url.trim_end_matches('/');
        trimmed.strip_suffix("/api/v4").unwrap_or(trimmed)
    }

    /// Render the Compose file for the isolated GitLab runner container (never contains secrets).
    pub(crate) fn compose(&self, filter_dir: Option<&Path>) -> String {
        let mut env = Map::new();
        let mut volumes = Vec::new();
        if let Some(dir) = filter_dir {
            env.insert(
                "DOCKER_HOST".into(),
                Value::String(format!("unix://{FILTER_DIRECTORY}/docker.sock")),
            );
            volumes.push(Value::String(format!(
                "{}:{FILTER_DIRECTORY}:ro",
                dir.display()
            )));
        }
        if let Some(ca) = &self.ca_file {
            volumes.push(Value::String(format!("{ca}:{CA_FILE_TARGET}:ro")));
            for key in ["SSL_CERT_FILE", "GIT_SSL_CAINFO", "CI_SERVER_TLS_CA_FILE"] {
                env.insert(key.into(), Value::String(CA_FILE_TARGET.into()));
            }
        }
        let mut service = Map::new();
        service.insert("image".into(), Value::String(self.image.clone()));
        // The runner reads its credentials from the private copy-in, never from arguments.
        service.insert("entrypoint".into(), json!(["sh", "-eu", "-c"]));
        service.insert("command".into(), json!([BOOTSTRAP]));
        service.insert("environment".into(), Value::Object(env));
        if !volumes.is_empty() {
            service.insert("volumes".into(), Value::Array(volumes));
        }
        if !self.extra_hosts.is_empty() {
            service.insert("extra_hosts".into(), json!(self.extra_hosts));
        }
        let mut root = Map::new();
        if let Some(network) = &self.network {
            service.insert("networks".into(), json!([network]));
            root.insert("networks".into(), json!({ network: { "external": true } }));
        }
        root.insert(
            "services".into(),
            json!({ SERVICE: Value::Object(service) }),
        );
        serde_norway::to_string(&Value::Object(root)).unwrap_or_default()
    }

    /// Render the `.wrq.toml` declaration submitted to the ledger.
    pub(crate) fn named_job_file(&self, name: &str) -> String {
        let timeout = Duration::from_secs(self.ci_cap_secs)
            .saturating_add(Duration::from_secs(self.grace_secs))
            .max(Duration::from_secs(60));
        let key = if name.is_empty() { JOB_NAME } else { name };
        let mut job = toml::Table::new();
        job.insert("kind".into(), "container".into());
        job.insert("compose".into(), COMPOSE_FILE.into());
        job.insert("service".into(), SERVICE.into());
        job.insert("cpus".into(), i64::from(self.cpus).into());
        job.insert("memory".into(), format!("{}m", self.memory_mib).into());
        job.insert("timeout".into(), format!("{}s", timeout.as_secs()).into());
        let mut jobs = toml::Table::new();
        jobs.insert(key.into(), toml::Value::Table(job));
        let mut root = toml::Table::new();
        root.insert("jobs".into(), toml::Value::Table(jobs));
        toml::to_string(&root).unwrap_or_default()
    }

    /// Build the admission ledger request.
    pub(crate) fn job_request(&self, id: JobId) -> JobRequest {
        JobRequest {
            id,
            kind: JobKind::Container,
            size: None,
            cpus: Some(self.cpus),
            memory_mib: Some(self.memory_mib),
            priority: Some(self.priority),
        }
    }

    /// A bind-mounted CA or an external network is a host-local dependency.
    pub(crate) fn requires_settings_host(&self) -> bool {
        self.ca_file.is_some() || self.network.is_some()
    }
}

fn read_token_file(path: &Path) -> Result<String> {
    let token = crate::forge_token::read(path, "GitLab")?;
    anyhow::ensure!(
        token.bytes().all(|byte| byte.is_ascii_graphic()),
        "invalid GitLab token"
    );
    Ok(token)
}

pub(crate) struct Claim {
    pub(crate) runner_id: u64,
    pub(crate) system_id: String,
}

impl Claim {
    fn record(&self, job: &Job) -> Result<()> {
        wrq_runner::snapshot_db::publish_noclobber(&bootstrap::path(job), |db| {
            db.execute_batch(
                "CREATE TABLE gitlab_claim (
                    attempt TEXT PRIMARY KEY, runner_id INTEGER NOT NULL CHECK (runner_id <> 0),
                    system_id TEXT NOT NULL CHECK (length(system_id) = 14)
                ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO gitlab_claim VALUES (?,?,?)",
                rusqlite::params![
                    job.attempt_id(),
                    self.runner_id.cast_signed(),
                    self.system_id
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn recorded(job: &Job) -> Option<Self> {
        wrq_runner::snapshot_db::load(&bootstrap::path(job), |db| {
            db.query_row(
                "SELECT runner_id,system_id FROM gitlab_claim WHERE attempt=? AND runner_id <> 0",
                [job.attempt_id()],
                |row| {
                    Ok(Self {
                        runner_id: row.get::<_, i64>(0)?.cast_unsigned(),
                        system_id: row.get(1)?,
                    })
                },
            )
        })
        .ok()
    }
}

#[derive(Serialize, Deserialize)]
struct Listener {
    system_id: String,
    config: String,
}

/// GitLab Runner reads `.runner_system_id` beside the named configuration file.
/// The registration is shared; the system ID must identify this particular process.
pub(crate) fn prepare(job: &mut Job) -> Result<()> {
    let ci = job.gitlab_ci.as_ref().context("missing GitLab request")?;
    let root = job
        .tree
        .parent()
        .and_then(Path::parent)
        .context("missing manager root")?;
    let token = read_token_file(&ci.token_file)?;
    let registration = gitlab_registry::acquire(root, ci, &token)?;
    let claim = Claim {
        runner_id: registration.runner_id,
        system_id: format!("r_{:.12}", uuid::Uuid::new_v4().simple().to_string()),
    };
    let config = toml::to_string(&json!({
        "runners": [{
            "name": "wrq", "url": ci.instance_url(), "executor": "docker",
            "token": registration.token,
            "docker": {"image": ci.default_job_image, "host": "unix:///run/wrq-ci/docker.sock"}
        }]
    }))
    .context("cannot encode GitLab runner configuration")?;
    claim.record(job)?;
    let listener = Listener {
        system_id: claim.system_id,
        config,
    };
    job.gitlab_ci.as_mut().expect("GitLab request").bootstrap = Some(
        crate::forgejo_job::SecretBytes(serde_json::to_vec(&listener)?),
    );
    Ok(())
}

/// Start one admitted GitLab CI job in an isolated ephemeral runner container.
pub(crate) fn start(
    runner: &Runner,
    job: &Job,
    request: RunRequest<'_>,
    admission: &Admission,
    fence: StartFence<'_, '_>,
) -> Result<Attempt> {
    let ci = job
        .gitlab_ci
        .as_ref()
        .context("missing GitLab CI launch request")?;
    let bytes = ci
        .bootstrap
        .as_ref()
        .context("missing manager GitLab bootstrap")?;
    let listener: Listener = serde_json::from_slice(&bytes.0)
        .map_err(|_decode| anyhow::anyhow!("invalid GitLab bootstrap"))?;
    let cpuset = match &admission.tests_pool {
        Some(share) => &share.ids,
        None => &job.cpu_ids,
    };
    let docker_socket = resolve_docker_socket_with(|key| std::env::var(key).ok())?;
    let filter = runner.start_container_api_proxy(&job.id, &docker_socket, cpuset)?;
    if let Err(error) = runner.set_gitlab_ci_policy(
        &job.id,
        ci.cpus,
        admission.memory_mib,
        &ci.valid_volumes,
        ci.project_id,
    ) {
        runner.stop_container_api_proxy(&job.id);
        return Err(error.into());
    }
    let started = (|| -> Result<Attempt> {
        let mut config = tempfile::NamedTempFile::new_in(&job.tree)?;
        config.write_all(listener.config.as_bytes())?;
        let mut identity = tempfile::NamedTempFile::new_in(&job.tree)?;
        identity.write_all(listener.system_id.as_bytes())?;
        fs::write(
            job.tree.join(&request.job.compose),
            ci.compose(Some(&filter)),
        )
        .context("cannot write Compose file for GitLab runner")?;
        let files = [
            (config.path().to_path_buf(), CONFIG_TARGET.to_owned()),
            (identity.path().to_path_buf(), SYSTEM_ID_TARGET.to_owned()),
        ];
        Ok(if let Some((images, mark)) = fence {
            runner.start_fenced(request, Some(&files), images, mark)?
        } else {
            runner.start_forgejo_with_files(request, &files)?
        })
    })();
    if started.is_err() {
        runner.stop_container_api_proxy(&job.id);
    }
    started
}

/// Apply a verified GitLab CI job status to the finished runner attempt.
/// A shared registration alone is not proof that this listener took the job.
pub(crate) fn apply_conclusion(
    attempt: &mut Attempt,
    status: &gitlab_api::GitlabJobStatus,
    expected_job: u64,
    claim: &Claim,
) -> bool {
    if status.id != expected_job
        || status.runner.as_ref().map(|r| r.id) != Some(claim.runner_id)
        || status
            .runner_manager
            .as_ref()
            .is_none_or(|m| m.system_id != claim.system_id)
    {
        return false;
    }
    match status.status.as_str() {
        "success" | "skipped" => {
            attempt.outcome = Some(Outcome::Passed);
            true
        }
        "canceled" => {
            attempt.outcome = Some(Outcome::Cancelled);
            true
        }
        "failed" => {
            if !matches!(attempt.outcome, Some(Outcome::Oom | Outcome::Timeout)) {
                let code = match attempt.outcome {
                    Some(Outcome::Failed(code)) if code != 0 => code,
                    _ => 1,
                };
                attempt.outcome = Some(Outcome::Failed(code));
            }
            true
        }
        _ => false,
    }
}

/// Verify the terminal result against the manager's durable claim evidence.
pub(crate) fn read_outcome(job: &Job, mut attempt: Attempt) -> thread::JoinHandle<Result<Attempt>> {
    let ci = job.gitlab_ci.clone();
    let claim = Claim::recorded(job);
    wrq_runner::spawn_named("gitlab-outcome", move || {
        if attempt.phase != Phase::Ended || !attempt.cleaned {
            return Ok(attempt);
        }
        let Some(ci) = ci else {
            return Ok(attempt);
        };
        let token = match read_token_file(&ci.token_file) {
            Ok(token) => token,
            Err(error) => {
                if attempt.outcome == Some(Outcome::Passed) {
                    attempt.outcome = Some(Outcome::Error(format!(
                        "cannot confirm GitLab job conclusion: {error}"
                    )));
                }
                return Ok(attempt);
            }
        };
        let mut confirmed = false;
        if let Some(claim) = claim {
            for attempt_idx in 0..OUTCOME_ATTEMPTS {
                if attempt_idx > 0 {
                    wrq_runner::clock::sleep_blocking(OUTCOME_RETRY_DELAY);
                }
                if let Ok(status) = gitlab_api::get_job(&ci.api_url, &token, &ci.project, ci.job_id)
                {
                    if apply_conclusion(&mut attempt, &status, ci.job_id, &claim) {
                        confirmed = true;
                        break;
                    }
                }
            }
        }
        if !confirmed && attempt.outcome == Some(Outcome::Passed) {
            attempt.outcome = Some(Outcome::Error(
                "GitLab CI job conclusion was not confirmed for this runner".into(),
            ));
        }
        Ok(attempt)
    })
}
