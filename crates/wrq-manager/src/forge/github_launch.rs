//! The manager acquires a GitHub Actions registration after admission and checks its
//! identity at settlement. Each attempt starts one fresh, one-job runner container.

#[path = "github_registration.rs"]
mod persistent;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use wrq_core::{Admission, GithubAuth, GithubConfig, GithubScope, JobId, JobKind, JobRequest};
use wrq_runner::{Attempt, Outcome, Phase, RunRequest, Runner};

use crate::{
    forge::{bootstrap, registration},
    forge_adapter::StartFence,
    forgejo_job::{
        ci_job_id, ci_priority, SecretBytes, COMPOSE_FILE, DEFAULT_CI_PRIORITY, JOB_NAME,
    },
    github::api as github_api,
    Job,
};

const FILTER_DIRECTORY: &str = "/run/wrq-ci";
const JIT_CONFIG_TARGET: &str = "/tmp/wrq-jit-config";
const CA_FILE_TARGET: &str = "/etc/home-lan-ca/ca.crt";
const SERVICE: &str = "job";
const KVM_CACHES: [(&str, &str); 3] = [
    (
        "cargo-registry",
        "/opt/wrq/tools/projects/wrq/cargo/registry",
    ),
    ("sccache", "/var/cache/sccache"),
    ("e2e-gate-cache", "/var/cache/e2e-gate"),
];
const JIT_BOOTSTRAP: &str = "cfg=\"$(cat /tmp/wrq-jit-config)\"\n\
    rm -f /tmp/wrq-jit-config\n\
    exec ./run.sh --jitconfig \"$cfg\"";
const OUTCOME_ATTEMPTS: usize = 3;
#[cfg(not(test))]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_secs(2);
#[cfg(test)]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_millis(5);

/// Launch parameters for one GitHub Actions job. Only the execution copy holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GithubCiRequest {
    /// GitHub REST API base URL (no trailing slash).
    pub(crate) api_url: String,
    /// Scope prefix (`/repos/{owner}/{repo}` or `/orgs/{org}`) for runner registration.
    pub(crate) scope_prefix: String,
    /// Manager-local path to the GitHub API token file.
    pub(crate) token_file: PathBuf,
    /// Use a leased persistent registration rather than a single-use JIT registration.
    #[serde(default)]
    pub(crate) reuse_registration: bool,
    /// Runner configuration, carried separately on the private runner RPC.
    #[serde(skip)]
    pub(crate) bootstrap: Option<SecretBytes>,
    /// Named forge table in `HostConfig::forges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) forge_name: Option<String>,
    /// Repository in `owner/name` form.
    pub(crate) repository: String,
    /// GitHub's numeric workflow job ID.
    pub(crate) job_id: u64,
    /// GitHub's numeric workflow run ID.
    pub(crate) run_id: u64,
    /// Exact validated custom labels offered to GitHub.
    pub(crate) labels: Vec<String>,
    /// Admitted whole CPUs.
    pub(crate) cpus: u32,
    /// Admitted memory limit in MiB.
    pub(crate) memory_mib: u64,
    /// Container image providing `./run.sh` (GitHub Actions runner).
    pub(crate) image: String,
    /// Grant only the manager-selected KVM runner access to the accelerator.
    pub(crate) kvm: bool,
    /// Optional extra container network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) network: Option<String>,
    /// Optional `host:ip` entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) extra_hosts: Vec<String>,
    /// Optional host CA certificate path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ca_file: Option<String>,
    /// Allowed named volumes for workflow containers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) valid_volumes: Vec<String>,
    /// Maximum job run time in seconds.
    pub(crate) ci_cap_secs: u64,
    /// Extra seconds after `ci_cap_secs` before wrq stops the runner container.
    pub(crate) grace_secs: u64,
    /// GitHub runner group ID for registration.
    #[serde(default = "default_runner_group_id")]
    pub(crate) runner_group_id: u64,
    /// Queue priority: `200` for high, `0` for low, otherwise `50`.
    pub(crate) priority: i32,
}

const fn default_runner_group_id() -> u64 {
    1
}

impl GithubCiRequest {
    /// Build a secret-free launch request from a validated GitHub config and waiting job.
    pub(crate) fn from_waiting(
        config: &GithubConfig,
        repository: &str,
        job_id: u64,
        run_id: u64,
        labels: Vec<String>,
        profile: crate::forgejo_job::CiProfile,
        runner: crate::github::RunnerImage<'_>,
    ) -> Result<Self> {
        let (image, kvm) = match runner {
            crate::github::RunnerImage::Ordinary(image) => (image, false),
            crate::github::RunnerImage::Kvm(image) => (image, true),
        };
        let GithubAuth::TokenFile(token_file) = &config.auth else {
            anyhow::bail!(
                "GitHub launch requires token_file; App authentication is not supported yet"
            )
        };
        let priority = ci_priority(&labels, DEFAULT_CI_PRIORITY);
        Ok(Self {
            api_url: config.api_url.clone(),
            scope_prefix: scope_prefix(&config.scope, repository),
            token_file: token_file.clone(),
            reuse_registration: config.reuse_registration,
            bootstrap: None,
            forge_name: None,
            repository: repository.to_owned(),
            job_id,
            run_id,
            labels,
            cpus: profile.cpus,
            memory_mib: profile.memory_mib,
            image: image.to_owned(),
            kvm,
            network: config.network.clone(),
            extra_hosts: config.extra_hosts.clone(),
            ca_file: config.ca_file.clone(),
            valid_volumes: config.valid_volumes.clone(),
            ci_cap_secs: config.ci_cap_secs,
            grace_secs: config.grace_secs,
            runner_group_id: config.runner_group_id.get(),
            priority,
        })
    }

    /// Disjoint wrq job ID for this GitHub Actions job.
    pub(crate) fn wrq_id(job_id: u64) -> String {
        ci_job_id(&format!("github:{job_id}"))
    }

    /// Render the Compose file for the isolated runner container (never contains secrets).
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
            for key in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "GIT_SSL_CAINFO"] {
                env.insert(key.into(), Value::String(CA_FILE_TARGET.into()));
            }
        }
        let mut root = Map::new();
        let mut service = Map::new();
        service.insert("image".into(), Value::String(self.image.clone()));
        if self.kvm {
            service.insert("devices".into(), json!(["/dev/kvm:/dev/kvm"]));
            let mut caches = Map::new();
            for (name, path) in self.cache_mounts().chain([
                ("target".into(), "/work/target"),
                ("tmp".into(), "/work/tmp"),
            ]) {
                volumes.push(Value::String(format!("{name}:{path}")));
                caches.insert(name, json!({}));
            }
            root.insert("volumes".into(), Value::Object(caches));
        }
        let command = if self.reuse_registration {
            persistent::BOOTSTRAP
        } else {
            JIT_BOOTSTRAP
        };
        service.insert(
            "command".into(),
            json!(["sh", "-eu", "-c", command.replace('$', "$$")]),
        );
        if !env.is_empty() {
            service.insert("environment".into(), Value::Object(env));
        }
        if !volumes.is_empty() {
            service.insert("volumes".into(), Value::Array(volumes));
        }
        if !self.extra_hosts.is_empty() {
            service.insert("extra_hosts".into(), json!(self.extra_hosts));
        }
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

    // A project like a/b-c has the same Docker-safe spelling as a-b/c.
    // Scope the keys before Compose resolves names, including the GitHub instance.
    pub(crate) fn cache_mounts(&self) -> impl Iterator<Item = (String, &'static str)> {
        self.kvm
            .then(|| {
                let scope = crate::forgejo_job::digest(&format!(
                    "{}\0{}",
                    self.api_url,
                    self.repository.to_ascii_lowercase()
                ));
                KVM_CACHES
                    .into_iter()
                    .map(move |(key, path)| (format!("{key}-{scope}"), path))
            })
            .into_iter()
            .flatten()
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
        if self.kvm {
            job.insert("tools".into(), true.into());
            let caches = self.cache_mounts().map(|(key, _)| key.into()).collect();
            job.insert("volumes".into(), toml::Value::Array(caches));
        }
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

    /// The device and its operator-built image, like the CA bind, are host-local.
    pub(crate) fn requires_settings_host(&self) -> bool {
        self.kvm || self.ca_file.is_some()
    }
}

/// Resolve the host container engine socket for the filtered CI proxy.
pub(crate) fn resolve_docker_socket_with(
    get_env: impl Fn(&str) -> Option<String>,
) -> Result<PathBuf> {
    if let Some(explicit) = get_env("WRQ_CONTAINER_SOCKET").filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(explicit));
    }
    if let Some(host) =
        get_env("DOCKER_HOST").and_then(|val| val.strip_prefix("unix://").map(PathBuf::from))
    {
        return Ok(host);
    }
    let mut candidates = vec![
        PathBuf::from("/var/run/docker.sock"),
        PathBuf::from("/run/podman/podman.sock"),
    ];
    if let Some(runtime_dir) = get_env("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime_dir).join("podman/podman.sock"));
    }
    candidates
        .into_iter()
        .find(|path| path.exists())
        .context("GitHub CI runner requires a local container engine socket")
}

/// API scope prefix for runner registration and deletion.
pub(crate) fn scope_prefix(scope: &GithubScope, repository: &str) -> String {
    match scope {
        GithubScope::Repositories(_) => format!("/repos/{repository}"),
        GithubScope::Organization(org) => format!("/orgs/{org}"),
    }
}

fn read_token_file(path: &Path) -> Result<String> {
    let token = crate::forge_token::read(path, "GitHub")?;
    anyhow::ensure!(
        token.bytes().all(|byte| byte.is_ascii_graphic()),
        "invalid GitHub token"
    );
    Ok(token)
}

/// Register once on the manager, never replaying a POST whose reply may have been lost.
pub(crate) fn prepare(job: &mut Job) -> Result<()> {
    let ci = job
        .github_ci
        .as_ref()
        .context("missing GitHub CI launch request")?;
    if ci.kvm {
        let grant = job.admitted.as_ref().context("missing KVM admission")?;
        anyhow::ensure!(
            grant.memory_mib >= ci.memory_mib,
            "KVM requires {} MiB but the host granted {} MiB",
            ci.memory_mib,
            grant.memory_mib
        );
    }
    let token = read_token_file(&ci.token_file)?;
    if ci.reuse_registration {
        let install = std::env::var_os("WRQ_GITHUB_RUNNER_DIR").map(PathBuf::from);
        let config = persistent::acquire(job, ci, &token, install.as_deref())?;
        job.github_ci.as_mut().expect("GitHub request").bootstrap = Some(config);
        return Ok(());
    }
    bootstrap::reserve(job)?;
    let jit = github_api::generate_jitconfig(
        &ci.api_url,
        &token,
        &ci.scope_prefix,
        &format!("wrq-{}", job.id),
        ci.runner_group_id,
        &ci.labels,
    )?;
    if let Err(error) = bootstrap::record(job, jit.runner_id, None) {
        remove_runner(ci, &token, jit.runner_id, &bootstrap::path(job));
        return Err(error);
    }
    job.github_ci.as_mut().expect("GitHub request").bootstrap =
        Some(SecretBytes(jit.encoded_jit_config.into_bytes()));
    Ok(())
}

/// Remove the manager's registration only on definitive non-start, not a lost start reply.
pub(crate) fn cleanup_failed_start(job: &Job) {
    let Some(ci) = job.github_ci.as_ref().filter(|ci| !ci.reuse_registration) else {
        return;
    };
    let Some(id) = bootstrap::recorded(job) else {
        return;
    };
    if let Ok(token) = read_token_file(&ci.token_file) {
        remove_runner(ci, &token, id, &bootstrap::path(job));
    }
}

/// Start one admitted GitHub Actions job in an isolated runner container.
pub(crate) fn start(
    runner: &Runner,
    job: &Job,
    request: RunRequest<'_>,
    admission: &Admission,
    fence: StartFence<'_, '_>,
) -> Result<Attempt> {
    let ci = job
        .github_ci
        .as_ref()
        .context("missing GitHub CI launch request")?;
    let config = ci
        .bootstrap
        .as_ref()
        .filter(|secret| !secret.0.is_empty())
        .context("missing GitHub runner configuration from manager")?;
    let cpuset = match &admission.tests_pool {
        Some(share) => &share.ids,
        None => &job.cpu_ids,
    };
    let docker_socket = resolve_docker_socket_with(|key| std::env::var(key).ok())?;
    let filter = runner.start_container_api_proxy(&job.id, &docker_socket, cpuset)?;
    let started = (|| -> Result<Attempt> {
        runner.set_github_ci_policy(&job.id, ci.cpus, admission.memory_mib, &ci.valid_volumes)?;
        // Docker copies the source mode. Keep the host directory private while allowing the
        // non-root Actions runner to read the copied file inside its isolated container.
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&job.tree)
            .context("cannot create private GitHub configuration directory")?;
        let path = temp.path().join("runner-config");
        fs::write(&path, &config.0)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        fs::write(
            job.tree.join(&request.job.compose),
            ci.compose(Some(&filter)),
        )
        .context("cannot write Compose file for GitHub runner")?;
        let target = if ci.reuse_registration {
            persistent::TARGET
        } else {
            JIT_CONFIG_TARGET
        };
        let files = [(path, target.to_owned())];
        let attempt = if let Some((images, mark)) = fence {
            runner.start_fenced(request, Some(&files), images, mark)?
        } else {
            runner.start_forgejo_with_files(request, &files)?
        };
        drop(temp);
        Ok(attempt)
    })();
    if started.is_err() {
        runner.stop_container_api_proxy(&job.id);
    }
    started
}

/// Apply a verified GitHub Actions job conclusion to the finished runner attempt.
/// Returns `true` when this attempt's runner claimed and completed the job.
pub(crate) fn apply_conclusion(
    attempt: &mut Attempt,
    status: &github_api::GithubJobStatus,
    job_id: u64,
    runner_id: u64,
    expected_runner: &str,
) -> bool {
    if status.id != job_id
        || status.runner_id != Some(runner_id)
        || status.runner_name.as_deref() != Some(expected_runner)
    {
        return false;
    }
    if status.status != "completed" {
        return false;
    }
    let Some(conclusion) = status.conclusion.as_deref() else {
        return false;
    };
    match conclusion {
        "success" | "neutral" | "skipped" => {
            attempt.outcome = Some(Outcome::Passed);
        }
        "cancelled" => {
            attempt.outcome = Some(Outcome::Cancelled);
        }
        "failure" | "timed_out" | "action_required" => {
            let code = match attempt.outcome {
                Some(Outcome::Failed(code)) if code != 0 => code,
                _ => 1,
            };
            attempt.outcome = Some(Outcome::Failed(code));
        }
        _ => return false,
    }
    true
}

fn remove_runner(ci: &GithubCiRequest, token: &str, runner_id: u64, record: &Path) {
    if matches!(
        github_api::delete_runner(&ci.api_url, token, &ci.scope_prefix, runner_id),
        Ok(true)
    ) {
        let _removed = fs::remove_file(record);
    }
}

/// Read the GitHub Actions conclusion once the ephemeral runner container has ended and cleaned up.
pub(crate) fn read_outcome(job: &Job, mut attempt: Attempt) -> thread::JoinHandle<Result<Attempt>> {
    let Some(ci) = job
        .github_ci
        .as_ref()
        .filter(|_| attempt.phase == Phase::Ended && attempt.cleaned)
    else {
        return wrq_runner::spawn_named("github-outcome", move || Ok(attempt));
    };
    let ci = ci.clone();
    let lease = ci
        .reuse_registration
        .then(|| registration::receipt(job))
        .flatten();
    let identity = if ci.reuse_registration {
        lease.as_ref().map(|r| (r.runner_id, r.name.clone()))
    } else {
        bootstrap::recorded(job).map(|id| (id, format!("wrq-{}", job.id)))
    };
    let record = bootstrap::path(job);
    wrq_runner::spawn_named("github-outcome", move || {
        let ((runner_id, expected_runner), token) = match identity
            .context("missing GitHub runner identity")
            .and_then(|id| Ok((id, read_token_file(&ci.token_file)?)))
        {
            Ok(credentials) => credentials,
            Err(error) => {
                if attempt.outcome == Some(Outcome::Passed) {
                    attempt.outcome = Some(Outcome::Error(format!(
                        "cannot confirm GitHub job conclusion: {error}"
                    )));
                }
                return Ok(attempt);
            }
        };
        let mut unclaimed = true;
        for attempt_idx in 0..OUTCOME_ATTEMPTS {
            if attempt_idx > 0 {
                wrq_runner::clock::sleep_blocking(OUTCOME_RETRY_DELAY);
            }
            let Ok(status) = github_api::get_job(&ci.api_url, &token, &ci.repository, ci.job_id)
            else {
                unclaimed = false;
                continue;
            };
            if apply_conclusion(
                &mut attempt,
                &status,
                ci.job_id,
                runner_id,
                &expected_runner,
            ) {
                if let Some(lease) = &lease {
                    lease.release()?;
                }
                // Keep the ID available if the manager restarts before saving the outcome.
                return Ok(attempt);
            }
            unclaimed &= status.id == ci.job_id
                && status.status == "queued"
                && status.runner_id.is_none()
                && status.runner_name.is_none();
        }
        if unclaimed && !ci.reuse_registration {
            remove_runner(&ci, &token, runner_id, &record);
        }
        if attempt.outcome == Some(Outcome::Passed) {
            attempt.outcome = Some(Outcome::Error(
                "GitHub Actions job conclusion was not confirmed for this runner".into(),
            ));
        }
        Ok(attempt)
    })
}
