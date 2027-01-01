//! The manager checks the Gitea queue and acquires a repository registration after admission.
//! The selected host receives a private `.runner` file and starts a fresh one-job daemon.
#[path = "gitea_claim.rs"]
mod claim;
#[path = "gitea_registration.rs"]
mod repository;
use super::{agent, decode, Gitea, JobRecord, Page, QueuedJob, PAGE_SIZE};
use crate::forge::{bootstrap, registration};
use crate::forge_adapter::StartFence;
use crate::forgejo_job::{
    ci_job_id, ci_priority, profile_for_labels, CiProfile, SecretBytes, COMPOSE_FILE,
    DEFAULT_CI_PRIORITY, JOB_NAME,
};
use anyhow::{Context, Result};
pub use claim::VerifiedClaim;
use serde::Deserialize;
use serde_json::json;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use wrq_core::{Admission, ForgejoConfig, GiteaConfig, JobId, JobKind, JobRequest};
use wrq_runner::{Attempt, LogLine, Outcome, Phase, RunRequest, Runner, Stream};

const CONFIG: &str = "wrq-gitea.yaml";
const FILTER: &str = "/run/wrq-ci";
const SERVICE: &str = "job";

/// A Gitea launch candidate with exact runner labels and a conservative pre-claim demand.
#[derive(Debug)]
pub struct LaunchPlan {
    job: u64,
    run: u64,
    repository: String,
    labels: Vec<String>,
    declared: CiProfile,
    profile: CiProfile,
    larger_cpu: Option<u64>,
    larger_memory: Option<u64>,
}

#[derive(Deserialize)]
struct JobStatus {
    id: u64,
    status: String,
    conclusion: Option<String>,
    runner_id: Option<u64>,
    runner_name: Option<String>,
    run_id: Option<u64>,
}

/// Gitea's registration ID with caller-proven no claim and a claim fence held through DELETE.
pub struct FencedUnclaimed(pub u64);

/// Result of an idle withdrawal decision. Errors also leave the reservation held for reconciliation.
#[derive(Debug, PartialEq, Eq)]
pub enum Withdrawal {
    /// Keep the registration, container, and full reservation until exit or a proven withdrawal.
    Retained(&'static str),
    /// Gitea accepted the DELETE. Check the daemon's exit and log before settling.
    Deleted,
}

#[derive(Deserialize)]
struct Registration {
    id: u64,
    name: String,
    busy: bool,
    ephemeral: bool,
}

impl Gitea {
    /// Plan a first-page candidate. An ascending first page proves the prefix, even when Gitea
    /// clamps the page size. Offset pages can omit an older queued job and cannot prove a head.
    ///
    /// `config` supplies the existing CI label, sizing and runner launch settings; this does not
    /// load `[forgejo]` from a host or introduce a Gitea configuration key.
    pub fn plan_launch(&self, job: u64, config: &ForgejoConfig) -> Result<LaunchPlan> {
        let agent = agent();
        let token = self.token()?;
        let (picked, queued) = self.head(&agent, &token, job)?;
        let labels = picked.waiting.labels;
        let folded = folded_labels(&labels);
        anyhow::ensure!(
            config
                .job_label
                .as_ref()
                .is_none_or(|label| folded.contains(&fold_label(label)))
                && !labels.is_empty()
                && labels.iter().all(|label| !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))),
            "Gitea job {job} does not have a supported runner label set"
        );
        // Gitea launch uses only CI profiles, not the freeze-ready opt-in.
        let (declared, _) = profile_for_labels(&folded, config).map_err(anyhow::Error::msg)?;
        let pending = self.first_page(&agent, &token, "pending")?;
        let mut plan = LaunchPlan {
            job,
            run: picked.waiting.run_id,
            repository: picked.repository,
            labels,
            declared,
            profile: declared,
            larger_cpu: None,
            larger_memory: None,
        };
        for candidate in queued.into_iter().chain(pending.jobs) {
            let subset = folded_labels(candidate.labels.as_deref().unwrap_or_default());
            if subset.iter().all(|label| folded.contains(label)) {
                let (demand, _) =
                    profile_for_labels(&subset, config).map_err(anyhow::Error::msg)?;
                if demand.cpus > plan.profile.cpus {
                    plan.profile.cpus = demand.cpus;
                    plan.larger_cpu = Some(candidate.id);
                }
                if demand.memory_mib > plan.profile.memory_mib {
                    plan.profile.memory_mib = demand.memory_mib;
                    plan.larger_memory = Some(candidate.id);
                }
            }
        }
        // A matching job can become eligible after either read, or be outside the prefix. A
        // subset can only keep the same explicit size label or drop it and take the default.
        plan.profile.cpus = plan.profile.cpus.max(config.default_cpus);
        plan.profile.memory_mib = plan
            .profile
            .memory_mib
            .max(u64::from(config.default_memory_gib) * 1024);
        Ok(plan)
    }

    fn first_page(&self, agent: &ureq::Agent, token: &str, status: &str) -> Result<Page> {
        self.get(
            agent,
            token,
            &format!("/admin/actions/jobs?status={status}&page=1&limit={PAGE_SIZE}"),
        )
    }

    fn head(
        &self,
        agent: &ureq::Agent,
        token: &str,
        id: u64,
    ) -> Result<(QueuedJob, Vec<JobRecord>)> {
        let mut jobs = self.first_page(agent, token, "queued")?.jobs;
        anyhow::ensure!(
            jobs.iter()
                .zip(jobs.iter().skip(1))
                .all(|(a, b)| a.id < b.id),
            "Gitea jobs are not in ascending id order"
        );
        let (index, picked) = jobs
            .iter()
            .enumerate()
            .find(|(_, job)| job.id == id)
            .context("Gitea job is not in the queued prefix")?;
        let labels = folded_labels(picked.labels.as_deref().unwrap_or_default());
        if let Some(older) = jobs.iter().take(index).find(|job| {
            job.labels
                .as_deref()
                .unwrap_or_default()
                .iter()
                .all(|label| labels.contains(&fold_label(label)))
        }) {
            anyhow::bail!("older eligible Gitea job {} precedes job {id}", older.id);
        }
        Ok((jobs.remove(index).queued()?, jobs))
    }
}

fn folded_labels(labels: &[String]) -> Vec<String> {
    labels.iter().map(|label| fold_label(label)).collect()
}

// Among non-ASCII characters, Go EqualFold equates only long s and Kelvin sign with ASCII.
// The labels wrq registers are restricted to ASCII; fold observations as well as offered labels.
fn fold_label(label: &str) -> String {
    label
        .chars()
        .map(|c| match c {
            'ſ' => 's',
            'K' => 'k',
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

impl LaunchPlan {
    /// The pre-claim demand that must fit before this runner is started.
    pub fn profile(&self) -> CiProfile {
        self.profile
    }

    /// The wrq job id associated with this handoff, disjoint from Forgejo's handles.
    pub fn id(&self) -> String {
        ci_job_id(&format!("gitea:{}", self.job))
    }

    /// The declaration to submit to the ledger, with the pre-claim CPU and memory demand.
    pub fn job_file(&self, config: &ForgejoConfig) -> String {
        let timeout = Duration::from_secs(config.ci_cap_secs)
            .saturating_add(Duration::from_secs(config.grace_secs));
        format!(
            "[jobs.{JOB_NAME}]\nkind = \"container\"\ncpus = {}\nmemory = \"{}MiB\"\ntimeout = \"{}s\"\n\
             compose = \"{COMPOSE_FILE}\"\nservice = \"{SERVICE}\"\n",
            self.profile.cpus, self.profile.memory_mib, timeout.as_secs(),
        )
    }

    /// Explain why this head cannot start when its pre-claim demand does not fit.
    pub fn waiting_for(&self) -> String {
        let reason = |job: Option<u64>, increased| match job {
            Some(id) => format!("subset Gitea job {id}"),
            None if increased => "a possible subset with default sizing".into(),
            None => "requested".into(),
        };
        format!(
            "Gitea job {} needs {} CPUs ({}) and {} MiB ({}) before claim",
            self.job,
            self.profile.cpus,
            reason(self.larger_cpu, self.profile.cpus > self.declared.cpus),
            self.profile.memory_mib,
            reason(
                self.larger_memory,
                self.profile.memory_mib > self.declared.memory_mib
            )
        )
    }

    /// Launch directly on the manager's local runner after validating its ledger grant.
    /// Pooled launches split registration and daemon startup across the private runner RPC.
    pub fn start(
        &self,
        gitea: &Gitea,
        config: &ForgejoConfig,
        runner: &Runner,
        request: RunRequest<'_>,
        admission: &Admission,
        fence: StartFence<'_, '_>,
    ) -> Result<Attempt> {
        let id = self.id();
        check_grant(&id, self.profile, &request, admission).with_context(|| self.waiting_for())?;
        let secret = self
            .register(gitea, &runner_name(runner, &id), &config.job_image, true)?
            .secret()?;
        Self::start_daemon(&secret, false, config, runner, request, admission, fence)
    }

    fn start_daemon(
        registration: &SecretBytes,
        once: bool,
        config: &ForgejoConfig,
        runner: &Runner,
        request: RunRequest<'_>,
        admission: &Admission,
        fence: StartFence<'_, '_>,
    ) -> Result<Attempt> {
        let id = request.id;
        let network = runner.default_network(id)?;
        let cpus = admission
            .tests_pool
            .as_ref()
            .map_or(admission.cpus.as_slice(), |share| &share.ids);
        let dir = request.tree;
        let runner_config = tempfile::NamedTempFile::new_in(dir)?;
        let mut secret = tempfile::NamedTempFile::new_in(dir)?;
        secret.write_all(&registration.0)?;
        serde_norway::to_writer(
            &runner_config,
            &Self::runner_config(id, runner, &network, admission, config),
        )?;
        let result = (|| {
            let filter =
                runner.start_container_api_proxy(id, Path::new(&config.docker_socket), cpus)?;
            let mut env = serde_json::Map::new();
            env.insert(
                "DOCKER_HOST".into(),
                json!(format!("unix://{FILTER}/docker.sock")),
            );
            let mut volumes = vec![json!({
                "type": "bind", "source": filter, "target": FILTER, "read_only": true,
                "bind": {"create_host_path": false}
            })];
            if let Some(ca_file) = &config.ca_file {
                volumes.push(json!({
                    "type": "bind", "source": ca_file, "target": "/etc/wrq-ca/ca.crt",
                    "read_only": true, "bind": {"create_host_path": false}
                }));
                env.insert("SSL_CERT_DIR".into(), json!("/etc/ssl/certs:/etc/wrq-ca"));
                env.insert("GIT_SSL_CAINFO".into(), json!("/etc/wrq-ca/ca.crt"));
            }
            let command: &[&str] = if once {
                &["gitea-runner", "--config", CONFIG, "daemon", "--once"]
            } else {
                &["gitea-runner", "--config", CONFIG, "daemon"]
            };
            let mut service = json!({
                "image": config.image, "entrypoint": [], "working_dir": "/data", "user": "0:0",
                "command": command,
                "environment": env,
                "security_opt": ["label=disable"],
                "volumes": volumes
            });
            if !config.extra_hosts.is_empty() {
                service["extra_hosts"] = json!(config.extra_hosts);
            }
            let mut compose = json!({"services": {SERVICE: service}});
            if let Some(net) = &config.network {
                compose["services"][SERVICE]["networks"] = json!(["default", net]);
                compose["networks"] = json!({net: {"external": true}});
            }
            std::fs::write(
                dir.join(&request.job.compose),
                serde_norway::to_string(&compose)?,
            )?;
            let files = [
                (runner_config.path().to_owned(), format!("/data/{CONFIG}")),
                (secret.path().to_owned(), "/data/.runner".into()),
            ];
            Ok(if let Some((images, mark)) = fence {
                runner.start_fenced(request, Some(&files), images, mark)?
            } else {
                runner.start_forgejo_with_files(request, &files)?
            })
        })();
        if result.is_err() {
            runner.stop_container_api_proxy(id);
        }
        result
    }

    fn runner_config(
        id: &str,
        runner: &Runner,
        network: &str,
        admission: &Admission,
        config: &ForgejoConfig,
    ) -> serde_json::Value {
        let tools = wrq_core::tools_volume::container_option(admission.tools_max_bytes);
        let mut valid_volumes = config.valid_volumes.clone();
        valid_volumes.push(wrq_core::tools_volume::NAME.to_owned());
        json!({
            "log": { "level": "info" }, "cache": { "enabled": false },
            "runner": { "file": ".runner", "capacity": 1, "timeout": format!("{}s", config.ci_cap_secs) },
            "container": { "network": network, "privileged": false, "require_docker": true,
                "docker_host": "-", "valid_volumes": valid_volumes, "options": format!(
                    "--cpus {} --memory {}m --label wrq.managed=true --label wrq.component=ci-task \
                     --label wrq.job={} --label wrq.runner={} --label wrq.host={} {tools}",
                     admission.cpu_count(), admission.memory_mib, id, runner.instance(), runner.config().host
                )
            }
        })
    }

    /// Withdraw only with fenced no-claim evidence, after the intended job leaves the queue
    /// or admission lapses. A 404 may conceal inaccessibility: retain until the admission
    /// deadline (no later than the attempt timeout), then reconsider if evidence is available.
    pub fn withdraw_idle(
        &self,
        gitea: &Gitea,
        runner: &Runner,
        admission_lapsed: bool,
        evidence: Option<FencedUnclaimed>,
    ) -> Result<Withdrawal> {
        const UNKNOWN: Withdrawal = Withdrawal::Retained("Gitea runner retained, claim unknown");
        let Some(FencedUnclaimed(id)) = evidence else {
            return Ok(UNKNOWN);
        };
        let agent = agent();
        let token = gitea.token()?;
        let route = format!("/repos/{}/actions/jobs/{}", self.repository, self.job);
        let response = gitea.request(&agent, &token, "GET", &route)?;
        let status = (response.status() != 404)
            .then(|| decode::<JobStatus>(response))
            .transpose()?;
        if let Some(status) = &status {
            anyhow::ensure!(status.id == self.job, "Gitea job id mismatch");
        }
        if !admission_lapsed && status.as_ref().is_none_or(|job| job.status == "queued") {
            return Ok(Withdrawal::Retained(
                "Gitea job still queued or unavailable before admission deadline",
            ));
        }
        if status.is_some_and(|job| job.runner_id == Some(id)) {
            return Ok(UNKNOWN);
        }
        gitea.delete_fenced(
            &agent,
            &token,
            &self.repository,
            id,
            &runner_name(runner, &self.id()),
        )
    }
}

impl Gitea {
    fn delete_fenced(
        &self,
        agent: &ureq::Agent,
        token: &str,
        repository: &str,
        id: u64,
        name: &str,
    ) -> Result<Withdrawal> {
        let route = format!("/repos/{repository}/actions/runners/{id}");
        let registration: Registration = self.get(agent, token, &route)?;
        anyhow::ensure!(
            id != 0 && registration.id == id && registration.ephemeral && registration.name == name,
            "Gitea registration does not match the fenced runner"
        );
        if registration.busy {
            return Ok(Withdrawal::Retained("Gitea runner retained, claim unknown"));
        }
        let response = self.request(agent, token, "DELETE", &route)?;
        anyhow::ensure!(
            response.status() == 204,
            "Gitea API HTTP {}",
            response.status()
        );
        Ok(Withdrawal::Deleted)
    }
}

fn check_grant(
    id: &str,
    profile: CiProfile,
    request: &RunRequest<'_>,
    admission: &Admission,
) -> Result<()> {
    anyhow::ensure!(
        request.id == id && admission.id == JobId::new(id),
        "Gitea launch id mismatch"
    );
    anyhow::ensure!(
        admission.cpu_count() >= profile.cpus as usize
            && admission.memory_mib >= profile.memory_mib,
        "insufficient Gitea runner grant"
    );
    anyhow::ensure!(
        request.cpu_ids == admission.cpus
            && request.tests_pool == admission.tests_pool.as_ref()
            && request.job.service == SERVICE,
        "Gitea runner placement differs from its ledger grant"
    );
    Ok(())
}

fn runner_name(runner: &Runner, id: &str) -> String {
    format!("wrq-{}-{id}", runner.instance())
}

/// Distinguish the daemon's idle deletion from a workflow failure after a DELETE was issued.
/// Claim evidence takes precedence; incomplete output must be reconciled rather than assumed idle.
pub fn idle_withdrawal(outcome: &Outcome, logs: &[LogLine]) -> bool {
    let daemon = || {
        logs.iter()
            .filter(|line| line.service == SERVICE && line.stream == Stream::Stderr)
    };
    *outcome == Outcome::Failed(1)
        && !logs.iter().any(|line| line.stream == Stream::Marker)
        && !daemon().any(|line| line.text.contains("msg=\"task started\""))
        && daemon().any(|line| {
            line.newline && line.text.starts_with("time=\"")
                && line.text.contains("level=error msg=\"server rejected the runner as unregistered, stopping poller\"")
                && line.text.contains("desc = unregistered runner")
        })
}

const OUTCOME_ATTEMPTS: usize = 3;
#[cfg(not(test))]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_secs(2);
#[cfg(test)]
const OUTCOME_RETRY_DELAY: Duration = Duration::from_millis(5);

stored_record! {
{
    /// Gitea Actions launch parameters. The stored job never includes runner credentials.
    #[derive(Debug, Clone, PartialEq, Eq)]
}
pub(crate) struct GiteaCiRequest as GiteaCiRecord : "GiteaCiRequest" {
    /// Gitea REST API v1 base URL (no trailing slash).
    pub(crate) api_url: String,
    /// Path to the Gitea admin API token file (never the secret contents).
    pub(crate) token_file: PathBuf,
    /// Manager-provisioned `.runner` file, carried separately on the private start request.
    #[serde(skip)]
    pub(crate) bootstrap: Option<SecretBytes>,
    /// Named forge table in `HostConfig::forges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) forge_name: Option<String>,
    /// Repository in `owner/name` form.
    pub(crate) repository: String,
    /// Gitea's numeric job ID.
    pub(crate) job_id: u64,
    /// Gitea's numeric run ID.
    pub(crate) run_id: u64,
    /// Exact validated runner labels offered to Gitea.
    pub(crate) labels: Vec<String>,
    /// Admitted whole CPUs.
    pub(crate) cpus: u32,
    /// Admitted memory limit in MiB.
    pub(crate) memory_mib: u64,
    /// Validated Gitea forge config used to build `LaunchPlan`.
    ~[serde(with = "wrq_core::stored_host_config::gitea")]
    pub(crate) config: GiteaConfig,
    /// Queue priority (`0` when `priority-low` is requested, else `50`).
    pub(crate) priority: i32,
}
}

impl GiteaCiRequest {
    /// Build a secret-free launch request from a validated Gitea config and queued job.
    pub(crate) fn from_waiting(
        config: &GiteaConfig,
        repository: &str,
        job_id: u64,
        run_id: u64,
        labels: Vec<String>,
        cpus: u32,
        memory_mib: u64,
    ) -> Self {
        let priority = ci_priority(&labels, DEFAULT_CI_PRIORITY);
        Self {
            api_url: config.api_url.clone(),
            token_file: config.token_file.clone(),
            bootstrap: None,
            forge_name: None,
            repository: repository.to_owned(),
            job_id,
            run_id,
            labels,
            cpus,
            memory_mib,
            config: config.clone(),
            priority,
        }
    }

    /// Disjoint wrq job ID for this Gitea Actions job.
    pub(crate) fn wrq_id(job_id: u64) -> String {
        ci_job_id(&format!("gitea:{job_id}"))
    }

    /// Render the placeholder Compose file persisted before admission.
    pub(crate) fn compose(&self) -> String {
        serde_norway::to_string(&json!({"services": {SERVICE: {"image": self.config.image}}}))
            .expect("Compose contains only YAML-compatible values")
    }

    /// Render the `.wrq.toml` declaration submitted to the ledger.
    pub(crate) fn named_job_file(&self, name: &str) -> String {
        let timeout = Duration::from_secs(self.config.ci_cap_secs)
            .saturating_add(Duration::from_secs(self.config.grace_secs))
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

    /// Only a CA bind mount requires the host that owns the forge settings.
    pub(crate) fn requires_settings_host(&self) -> bool {
        self.config.ca_file.is_some()
    }
}

fn attempt_name(job: &crate::Job) -> String {
    format!("wrq-{}-{}", job.attempt_number, job.id)
}

/// Recheck the admitted job and exchange the manager's credentials for one runner identity.
pub(crate) fn prepare(job: &mut crate::Job) -> Result<()> {
    let Some(ci) = &job.gitea_ci else {
        return Ok(());
    };
    let gitea = Gitea::new(&ci.api_url, &ci.token_file);
    let config = ci.config.to_forgejo_config(String::new());
    let plan = gitea.plan_launch(ci.job_id, &config)?;
    anyhow::ensure!(
        plan.repository == ci.repository && plan.run == ci.run_id && plan.labels == ci.labels,
        "Gitea launch candidate changed since intake"
    );
    anyhow::ensure!(
        plan.profile.cpus <= ci.cpus && plan.profile.memory_mib <= ci.memory_mib,
        "{}",
        plan.waiting_for()
    );
    let secret = if ci.config.reuse_registration {
        registration::acquire(
            job,
            |id, name| plan.availability(&gitea, id, name),
            |name| {
                plan.register(&gitea, name, &ci.config.job_image, false)
                    .map(registration::Identity::Gitea)
            },
        )?
    } else {
        let name = attempt_name(job);
        bootstrap::reserve(job)?;
        let runner = plan.register(&gitea, &name, &ci.config.job_image, true)?;
        if let Err(error) = bootstrap::record(job, runner.id, None) {
            remove_unstarted(ci, runner.id, &name);
            return Err(error);
        }
        runner.secret()?
    };
    job.gitea_ci
        .as_mut()
        .context("missing Gitea launch request")?
        .bootstrap = Some(secret);
    Ok(())
}

fn remove_unstarted(ci: &GiteaCiRequest, id: u64, name: &str) {
    let gitea = Gitea::new(&ci.api_url, &ci.token_file);
    if let Ok(token) = gitea.token() {
        if gitea
            .delete_fenced(&agent(), &token, &ci.repository, id, name)
            .is_err()
        {
            eprintln!("wrq: could not confirm removal of unstarted Gitea runner {id}");
        }
    }
}

/// Only a proven non-start fences the runner. A lost start reply is not such proof.
pub(crate) fn cleanup_failed_start(job: &crate::Job) {
    if let Some(ci) = &job.gitea_ci {
        if ci.config.reuse_registration {
            return;
        }
        if let Some(id) = bootstrap::recorded(job) {
            remove_unstarted(ci, id, &attempt_name(job));
        }
    }
}

/// Start one admitted Gitea Actions job in a fresh runner container.
pub(crate) fn start(
    runner: &Runner,
    job: &crate::Job,
    request: RunRequest<'_>,
    admission: &Admission,
    fence: StartFence<'_, '_>,
) -> Result<Attempt> {
    let ci = job
        .gitea_ci
        .as_ref()
        .context("missing Gitea CI launch request")?;
    let registration = ci
        .bootstrap
        .as_ref()
        .context("missing manager-provisioned Gitea runner registration")?;
    check_grant(
        &job.id,
        CiProfile {
            cpus: ci.cpus,
            memory_mib: ci.memory_mib,
        },
        &request,
        admission,
    )?;
    let docker_socket =
        crate::github_launch::resolve_docker_socket_with(|key| std::env::var(key).ok())?;
    let forgejo_cfg = ci
        .config
        .to_forgejo_config(docker_socket.to_string_lossy().into_owned());
    LaunchPlan::start_daemon(
        registration,
        ci.config.reuse_registration,
        &forgejo_cfg,
        runner,
        request,
        admission,
        fence,
    )
}

/// Apply a Gitea Actions job status to a finished runner attempt.
pub(crate) fn apply_status(attempt: &mut Attempt, status: &str) -> bool {
    match status {
        "success" | "skipped" => {
            attempt.outcome = Some(Outcome::Passed);
            true
        }
        "cancelled" => {
            attempt.outcome = Some(Outcome::Cancelled);
            true
        }
        "failure" => {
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

struct ExpectedClaim {
    job_id: u64,
    run_id: u64,
    runner_id: Option<u64>,
    receipt: Option<registration::Receipt>,
}

/// Read the Gitea Actions conclusion once the one-job runner container has ended.
pub(crate) fn read_outcome(
    job: &crate::Job,
    mut attempt: Attempt,
) -> thread::JoinHandle<Result<Attempt>> {
    let launch = job.gitea_ci.as_ref().map(|ci| {
        let (runner_id, receipt) = if ci.config.reuse_registration {
            let receipt = registration::receipt(job);
            (receipt.as_ref().map(|r| r.runner_id), receipt)
        } else {
            (bootstrap::recorded(job), None)
        };
        (
            Gitea::new(&ci.api_url, &ci.token_file),
            format!("/repos/{}/actions/jobs/{}", ci.repository, ci.job_id),
            ExpectedClaim {
                job_id: ci.job_id,
                run_id: ci.run_id,
                runner_id,
                receipt,
            },
        )
    });
    wrq_runner::spawn_named("gitea-outcome", move || {
        if attempt.phase != Phase::Ended || !attempt.cleaned {
            return Ok(attempt);
        }
        if let Some((gitea, route, expected)) = launch {
            if let Err(error) = confirm(&mut attempt, &gitea, &route, &expected) {
                if attempt.outcome == Some(Outcome::Passed) {
                    attempt.outcome = Some(Outcome::Error(format!(
                        "cannot confirm Gitea job conclusion: {error}"
                    )));
                }
            } else if let Some(receipt) = expected.receipt {
                receipt.release()?;
            }
        }
        Ok(attempt)
    })
}

fn confirm(
    attempt: &mut Attempt,
    gitea: &Gitea,
    route: &str,
    expected: &ExpectedClaim,
) -> Result<()> {
    let runner_id = expected
        .runner_id
        .filter(|&id| id > 0)
        .context("missing Gitea runner ID")?;
    let token = gitea.token()?;
    let agent = agent();
    for index in 0..OUTCOME_ATTEMPTS {
        if index > 0 {
            wrq_runner::clock::sleep_blocking(OUTCOME_RETRY_DELAY);
        }
        let Ok(job) = gitea.get::<JobStatus>(&agent, &token, route) else {
            continue;
        };
        anyhow::ensure!(job.id == expected.job_id, "Gitea job ID mismatch");
        let Some(id) = job.runner_id.filter(|&id| id > 0) else {
            continue;
        };
        anyhow::ensure!(id == runner_id, "Gitea runner ID mismatch");
        if let Some(receipt) = &expected.receipt {
            anyhow::ensure!(
                job.run_id == Some(expected.run_id)
                    && job.runner_name.as_deref() == Some(receipt.name.as_str()),
                "Gitea run or runner name mismatch"
            );
        }
        let conclusion = if job.status == "completed" {
            job.conclusion.as_deref().unwrap_or_default()
        } else {
            &job.status
        };
        if apply_status(attempt, conclusion) {
            return Ok(());
        }
    }
    anyhow::bail!("Gitea Actions job conclusion was not confirmed")
}
