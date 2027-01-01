//! Lookup waiting Forgejo CI jobs without exposing credentials in diagnostics.
use crate::forgejo_registration::{Format, Registration};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;
use wrq_core::{COMPONENT_CI_TASK, LABEL_COMPONENT, LABEL_JOB, LABEL_MANAGED};

pub use crate::forge_adapter::WaitingJob;

/// Where the home CA is inside a container the runner creates.
pub const CA_TARGET: &str = "/etc/home-lan-ca.crt";

/// What the containers of a task need to reach an instance that has a private name and a private
/// CA, from the named forge's keys `extra_hosts` and `ca_file`; empty when neither is set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reach {
    /// `host:ip` entries, each an `--add-host` option.
    pub extra_hosts: Vec<String>,
    /// The CA on the Docker host, mounted read-only.
    pub ca_file: Option<String>,
    /// Host paths and named volumes permitted to workflows.
    #[serde(default)]
    pub valid_volumes: Vec<String>,
    /// The admitted host's tools volume cap, in bytes.
    #[serde(default)]
    pub tools_max_bytes: Option<u64>,
    /// The scheme, host and port (`https://git.example.test`) of the registration's address, for
    /// git's `sslCAInfo`. Empty from `of`: `one_job_config` sets it from the registration it writes.
    pub origin: String,
}

impl Reach {
    /// The reach the config asks for.
    pub fn of(config: &wrq_core::ForgejoConfig) -> Self {
        Self {
            extra_hosts: config.extra_hosts.clone(),
            ca_file: config.ca_file.clone(),
            valid_volumes: config.valid_volumes.clone(),
            tools_max_bytes: None,
            origin: String::new(),
        }
    }

    /// The `container.options` words that follow the limits and labels.
    fn options(&self) -> String {
        let hosts = self
            .extra_hosts
            .iter()
            .map(|host| format!(" --add-host={host}"));
        let ca = self
            .ca_file
            .iter()
            .map(|ca| format!(" -v {ca}:{CA_TARGET}:ro"));
        hosts.chain(ca).collect()
    }

    /// The `runner.envs` that make a task's Node and git trust the CA.
    fn envs(&self) -> Vec<(&'static str, String)> {
        if self.ca_file.is_none() {
            return Vec::new();
        }
        vec![
            ("NODE_EXTRA_CA_CERTS", CA_TARGET.to_owned()),
            ("GIT_CONFIG_COUNT", "1".to_owned()),
            (
                "GIT_CONFIG_KEY_0",
                format!("http.{}/.sslCAInfo", self.origin),
            ),
            ("GIT_CONFIG_VALUE_0", CA_TARGET.to_owned()),
        ]
    }
}

/// Generate one-job config from Forgejo runner v13.2.0's default configuration: the task's
/// container options, network and `runner.timeout` (in seconds) are the only differences. The
/// options label the job, service and docker-action containers the runner creates for the task
/// with wrq's labels for `job` and `runner` (the runner names its volumes at random and creates them
/// unlabelled, so these containers are what cleanup finds them by; the step container of a
/// `uses: docker://` step gets no options and stays unlabelled). The configured workflow volumes
/// and the CA source are allowed in `valid_volumes`.
///
/// The runner declares the labels of `runner.labels` (or of its connection), never those of a
/// `.runner` file, so the registration's own labels, else wrq's `labels`, go there. A registration
/// in the connections format is merged as the config's only connection, `forgejo`, with those
/// labels; that config then holds the token: its file is private, and the caller removes it once
/// the container has its copy. A `.runner` registration adds only `runner.labels`. `reach` adds
/// its hosts and CA mount to the options and its variables to `runner.envs`; git's `sslCAInfo` key
/// there names the origin of the registration's address, which is where a job clones from.
#[expect(
    clippy::too_many_arguments,
    reason = "one-job config takes the request's explicit settings"
)]
pub fn one_job_config(
    cpus: &str,
    memory: &str,
    timeout_secs: u64,
    network: &str,
    (job, runner, host): (&str, &str, &str),
    registration: Option<(&Registration, &[String])>,
    reach: &Reach,
    trace_claim: bool,
) -> Result<String> {
    let mut config: serde_norway::Value = serde_norway::from_str(include_str!(
        "../../tests/fixtures/forgejo-runner-v13.2.0.yaml"
    ))
    .context("invalid Forgejo runner default config fixture")?;
    // v13.2.0 logs fetch timeouts only at trace. Exit 2 without the complete
    // trace cannot distinguish an empty exact-handle reply from a fetch fault.
    // Only enable it for the supported runner, whose launcher filters the extra
    // output on both streams before Docker captures it.
    if trace_claim {
        config["log"]["level"] = "trace".into();
    }
    let container = config
        .get_mut("container")
        .and_then(serde_norway::Value::as_mapping_mut)
        .context("Forgejo runner default config has no container mapping")?;
    let pin = if cpus.is_empty() {
        String::new()
    } else {
        format!("--cpuset-cpus {cpus} ")
    };
    container.insert(
        serde_norway::Value::String("options".into()),
        serde_norway::Value::String(format!(
            "{pin}--memory {memory} --label {LABEL_MANAGED}=true \
             --label {LABEL_COMPONENT}={COMPONENT_CI_TASK} --label {LABEL_JOB}={job} \
             --label wrq.runner={runner} --label wrq.host={host}{} {}",
            reach.options(),
            wrq_core::tools_volume::container_option(
                reach
                    .tools_max_bytes
                    .unwrap_or(wrq_core::tools_volume::DEFAULT_MAX_BYTES)
            )
        )),
    );
    container.insert("network".into(), network.into());
    let mut volumes = reach.valid_volumes.clone();
    if let Some(ca) = &reach.ca_file {
        if !volumes.contains(ca) {
            volumes.push(ca.clone());
        }
    }
    if !volumes
        .iter()
        .any(|name| name == wrq_core::tools_volume::NAME)
    {
        volumes.push(wrq_core::tools_volume::NAME.to_owned());
    }
    container.insert("valid_volumes".into(), serde_norway::to_value(volumes)?);
    let runner = config
        .get_mut("runner")
        .and_then(serde_norway::Value::as_mapping_mut)
        .context("Forgejo runner default config has no runner mapping")?;
    runner.insert(
        serde_norway::Value::String("timeout".into()),
        serde_norway::Value::String(format!("{timeout_secs}s")),
    );
    if let Some(envs) = runner
        .get_mut("envs")
        .and_then(serde_norway::Value::as_mapping_mut)
    {
        let mut reach = reach.clone();
        if let Some((registration, _)) = registration {
            let url = registration.instance.as_str();
            reach.origin = url.split_once("://").map_or_else(
                || url.to_owned(),
                |(scheme, rest)| format!("{scheme}://{}", rest.split('/').next().unwrap_or(rest)),
            );
        }
        for (name, value) in reach.envs() {
            envs.insert(name.into(), value.into());
        }
    }
    if let Some((registration, labels)) = registration {
        let labels = if registration.labels.is_empty() {
            labels
        } else {
            &registration.labels
        };
        if registration.format == Format::Connections {
            let connections = serde_norway::to_value(serde_json::json!({ "forgejo": {
                "url": registration.instance,
                "uuid": registration.uuid,
                "token": registration.token(),
                "labels": labels,
            } }))?;
            let server = config
                .get_mut("server")
                .and_then(serde_norway::Value::as_mapping_mut)
                .context("Forgejo runner default config has no server mapping")?;
            server.insert("connections".into(), connections);
        } else {
            let runner = config
                .get_mut("runner")
                .and_then(serde_norway::Value::as_mapping_mut)
                .context("Forgejo runner default config has no runner mapping")?;
            runner.insert("labels".into(), serde_norway::to_value(labels)?);
        }
    }
    serde_norway::to_string(&config).context("cannot serialize Forgejo runner config")
}

#[derive(Deserialize)]
struct Record {
    handle: String,
    runs_on: Vec<String>,
    status: String,
    #[serde(default)]
    repo_id: u64,
    #[serde(default)]
    run_id: u64,
    #[serde(default)]
    name: String,
}

/// Select waiting jobs not already seen, deduplicating handles in the response.
pub fn new_jobs<S: std::hash::BuildHasher>(
    response: &str,
    seen: &HashSet<String, S>,
) -> Result<Vec<WaitingJob>> {
    Ok(decode_jobs(response, seen)?.0)
}

fn decode_jobs<S: std::hash::BuildHasher>(
    response: &str,
    seen: &HashSet<String, S>,
) -> Result<(Vec<WaitingJob>, bool)> {
    const MAX_WAITING_RESPONSE: usize = 50;
    // Forgejo returns JSON null when the Go slice of results is nil.
    let records = serde_json::from_str::<Option<Vec<Record>>>(response)
        .context("invalid Forgejo waiting jobs response")?
        .unwrap_or_default();
    // Forgejo 16.0.6 (1aa13944143b): both routes call shared.GetActionRunJobs,
    // whose FindTaskOptions has no page size; db.Find limits only positive page sizes.
    // A large response is still usable for placement, but not proof of completeness.
    let complete = records.len() < MAX_WAITING_RESPONSE;
    let mut known = HashSet::new();
    let jobs = records
        .into_iter()
        .filter_map(|record| {
            if record.status == "waiting"
                && !seen.contains(&record.handle)
                && known.insert(record.handle.clone())
            {
                Some(WaitingJob {
                    handle: record.handle,
                    labels: record.runs_on,
                    repo_id: record.repo_id,
                    run_id: record.run_id,
                    name: record.name,
                    head_sha: None,
                    metadata: None,
                })
            } else {
                None
            }
        })
        .collect();
    Ok((jobs, complete))
}

/// A repository metadata request was refused for lack of the repository scope.
#[derive(Debug)]
pub(crate) struct MissingRepositoryScope;

impl std::fmt::Display for MissingRepositoryScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("token lacks read:repository")
    }
}

impl std::error::Error for MissingRepositoryScope {}

static METADATA_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    super::poll_http::agent_builder()
        .timeout(Duration::from_secs(3))
        .timeout_connect(Duration::from_secs(1))
        .timeout_read(Duration::from_secs(1))
        .timeout_write(Duration::from_secs(1))
        .build()
});

/// Ask a metadata route with a short timeout; never include credentials in errors.
pub(crate) fn metadata(url: &str, token_file: &Path) -> Result<serde_json::Value> {
    let token = read_token(token_file)?;
    let response = METADATA_AGENT
        .get(url)
        .set("Authorization", &format!("token {token}"))
        .call()
        .map_err(|error| {
            if let ureq::Error::Status(403, response) = error {
                let body = response.into_string().unwrap_or_default();
                let missing = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|v| v.get("message")?.as_str().map(str::to_owned))
                    .is_some_and(|message| message == "token does not have at least one of required scope(s): [read:repository]");
                if missing {
                    return anyhow::Error::new(MissingRepositoryScope);
                }
            }
            anyhow::anyhow!("Forgejo metadata request failed")
        })?;
    let body = response
        .into_string()
        .context("cannot read Forgejo metadata response")?;
    serde_json::from_str(&body).context("invalid Forgejo metadata response")
}

/// Resolve a repository id using Forgejo's repositories API.
pub(crate) fn repository_name(base: &str, id: u64, token_file: &Path) -> Result<String> {
    let value = metadata(&format!("{base}/repositories/{id}"), token_file)?;
    let name = value
        .get("full_name")
        .and_then(serde_json::Value::as_str)
        .context("repository has no full name")?;
    anyhow::ensure!(
        value.get("id").and_then(serde_json::Value::as_u64) == Some(id),
        "repository id mismatch"
    );
    anyhow::ensure!(
        name.split('/').count() == 2
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
        "invalid repository name"
    );
    Ok(name.to_owned())
}

/// Read the immutable facts of a Forgejo run, by its global id.
pub(crate) fn run_metadata(
    base: &str,
    repository: &str,
    id: u64,
    token_file: &Path,
) -> Result<serde_json::Value> {
    metadata(
        &format!("{base}/repos/{repository}/actions/runs/{id}"),
        token_file,
    )
}

/// Read a token from a host file with mode 600.
pub fn read_token(path: &Path) -> Result<String> {
    crate::forge_token::read(path, "Forgejo")
}

/// Fetch and filter one repository's waiting jobs using the host token file.
pub fn waiting_jobs<S: std::hash::BuildHasher>(
    base: &str,
    repository: &str,
    token_file: &Path,
    seen: &HashSet<String, S>,
) -> Result<Vec<WaitingJob>> {
    Ok(waiting_jobs_polled(base, repository, &read_token(token_file)?, seen)?.0)
}

pub(crate) fn waiting_jobs_polled<S: std::hash::BuildHasher>(
    base: &str,
    repository: &str,
    token: &str,
    seen: &HashSet<String, S>,
) -> Result<(Vec<WaitingJob>, bool)> {
    let (owner, name) = repository
        .split_once('/')
        .context("Forgejo repository must be owner/name")?;
    anyhow::ensure!(
        !owner.is_empty() && !name.is_empty() && !name.contains('/'),
        "Forgejo repository must be owner/name"
    );
    fetch(
        &format!("{base}/repos/{owner}/{name}/actions/runners/jobs"),
        token,
        seen,
    )
}

/// Fetch and filter every waiting job of the instance from the admin route, using the host token
/// file; the token must be a site administrator's with the `read:admin` scope.
pub fn instance_jobs<S: std::hash::BuildHasher>(
    base: &str,
    token_file: &Path,
    seen: &HashSet<String, S>,
) -> Result<Vec<WaitingJob>> {
    Ok(instance_jobs_polled(base, &read_token(token_file)?, seen)?.0)
}

pub(crate) fn instance_jobs_polled<S: std::hash::BuildHasher>(
    base: &str,
    token: &str,
    seen: &HashSet<String, S>,
) -> Result<(Vec<WaitingJob>, bool)> {
    fetch(&format!("{base}/admin/actions/runners/jobs"), token, seen)
}

static WAITING_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    super::poll_http::agent_builder()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(5))
        .timeout_write(Duration::from_secs(5))
        .build()
});

/// Ask one waiting-jobs route and filter the answer.
fn fetch<S: std::hash::BuildHasher>(
    url: &str,
    token: &str,
    seen: &HashSet<String, S>,
) -> Result<(Vec<WaitingJob>, bool)> {
    let response = WAITING_AGENT
        .get(url)
        .set("Authorization", &format!("token {token}"))
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(code, _) => {
                anyhow::anyhow!("Forgejo waiting jobs request failed with HTTP {code}")
            }
            ureq::Error::Transport(transport) => anyhow::anyhow!(
                "Forgejo waiting jobs transport failed: {}",
                transport.kind()
            ),
        })?;
    let body = response
        .into_string()
        .context("cannot read Forgejo waiting jobs response")?;
    decode_jobs(&body, seen)
}

/// Ask the admin waiting-jobs route once with the token and say what Forgejo answers: nothing when
/// it accepts the token, else the HTTP status with Forgejo's own `message`, or the transport fault
/// (a refused connection, a TLS error). The token is in no message.
pub fn probe_instance(base: &str, token: &str) -> Result<()> {
    let agent = crate::http_tls::agent_builder()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(5))
        .timeout_write(Duration::from_secs(5))
        .build();
    agent
        .get(&format!("{base}/admin/actions/runners/jobs?labels="))
        .set("Authorization", &format!("token {token}"))
        .call()
        .map(drop)
        .map_err(|error| match error {
            ureq::Error::Status(code, response) => {
                let body = response.into_string().unwrap_or_default();
                let message = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|json| json.get("message")?.as_str().map(str::to_owned));
                match message {
                    Some(message) => anyhow::anyhow!("HTTP {code}: {message}"),
                    None => anyhow::anyhow!("HTTP {code}"),
                }
            }
            ureq::Error::Transport(transport) => {
                anyhow::anyhow!("request failed ({}): {transport}", transport.kind())
            }
        })
}

/// Poll the configured repositories once, leaving the caller's seen set unchanged on error. This is
/// the `repositories` scope only; under `scope = "instance"` the list is empty and so is the result.
pub fn poll<S: std::hash::BuildHasher>(
    base: &str,
    config: &wrq_core::ForgejoConfig,
    seen: &HashSet<String, S>,
) -> Result<Vec<WaitingJob>> {
    if config.repositories.is_empty() {
        return Ok(Vec::new());
    }
    let token = read_token(Path::new(&config.token_file))?;
    let mut known: HashSet<String> = seen.iter().cloned().collect();
    let mut jobs = Vec::new();
    for repository in &config.repositories {
        for job in waiting_jobs_polled(base, repository, &token, &known)?.0 {
            if config
                .job_label
                .as_ref()
                .is_some_and(|label| !job.labels.contains(label))
            {
                continue;
            }
            known.insert(job.handle.clone());
            jobs.push(job);
        }
    }
    Ok(jobs)
}
