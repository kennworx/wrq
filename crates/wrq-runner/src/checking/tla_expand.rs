//! Pure TLA expansion over the ledger's admission, using the ordinary container runner.
use crate::{Error, ExecRequest};
use std::{collections::BTreeMap, time::Duration};
use wrq_core::{Admission, ContainerJob, Resources, SizeSpec, TlaInput, TlaJob};

/// The generated compose service, container declaration and supervisor inputs.
pub struct TlaExpansion {
    /// Ordinary container job consumed by the shared lifecycle.
    pub job: ContainerJob,
    /// A compose file with no job-tree mounts or per-job image build.
    pub compose: String,
    /// Immutable engine input plus admitted resources.
    pub exec: ExecRequest,
}

/// Expand a selected configuration using the actual admission, never a second allocation.
pub fn expand_tla(
    name: &str,
    job: &TlaJob,
    input: &TlaInput,
    admission: &Admission,
    size: &SizeSpec,
) -> Result<TlaExpansion, Error> {
    let cfg = job
        .cfgs
        .iter()
        .find(|cfg| cfg.name() == input.configuration)
        .ok_or_else(|| Error::Invalid("configuration is not declared in the job file".into()))?;
    let resolved = cfg.resolved_settings(job);
    let cap = resolved.timeout.map_or(
        Duration::from_secs(size.time_cap_secs),
        wrq_core::Timeout::duration,
    );
    let cpus = u32::try_from(admission.cpus.len()).map_err(|e| Error::Invalid(e.to_string()))?;
    let memory = format!("{}MiB", admission.memory_mib)
        .parse()
        .map_err(|e: wrq_core::JobUnitError| Error::Invalid(e.to_string()))?;
    Ok(TlaExpansion {
        job: ContainerJob { platforms: None, name: name.into(), priority: job.priority, timeout: cap, resources: Resources { cpus, memory }, compose: "compose.yml".into(), service: "job".into(), command: vec!["wrq".into(), "exec".into(), "/job".into(), "--engines".into(), "/opt/wrq".into()], sidecars: BTreeMap::new(), privileged_services: std::collections::BTreeSet::new(), freeze: false, rerun_on_loss: job.rerun_on_loss, scratch: true, image: None, tools: false, tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES, volumes: vec![], outputs: vec!["state".into()], env: wrq_core::JobEnv::default() },
        compose: format!("services:\n  job:\n    image: ghcr.io/martynovs/wrq-model-check:{}\n    pull_policy: missing\n    working_dir: /job\n", include_str!("../../../../docker.compose/model-check-image-tag").trim()),
        exec: ExecRequest { quint: None, prior_levels: Vec::new(), prior_running_ms: 0, recovery: None, engine: resolved.engine, autosymmetry: resolved.autosymmetry, spec: job.spec.clone(), options: job.tlc_opts.clone(), cpus, memory_mib: admission.memory_mib, cap_secs: cap.as_secs(), disk_cap_bytes: size.disk_cap_mib.map(|mib| mib * 1024 * 1024), identity: input.identity.clone(), simulate: resolved.simulate, continue_on_error: resolved.continue_on_error, coverage: resolved.coverage, env: resolved.env.values().clone() },
    })
}

/// Expand a Quint declaration with the admitted resources and prepare inputs.
pub fn expand_quint(
    name: &str,
    job: &wrq_core::QuintJob,
    input: &TlaInput,
    admission: &Admission,
    size: &SizeSpec,
) -> Result<TlaExpansion, Error> {
    let cap = job.timeout.map_or(
        Duration::from_secs(size.time_cap_secs),
        wrq_core::Timeout::duration,
    );
    let cpus = u32::try_from(admission.cpus.len()).map_err(|e| Error::Invalid(e.to_string()))?;
    let memory = format!("{}MiB", admission.memory_mib)
        .parse()
        .map_err(|e: wrq_core::JobUnitError| Error::Invalid(e.to_string()))?;
    Ok(TlaExpansion {
        job: ContainerJob { platforms: None, name: name.into(), priority: job.priority, timeout: cap, resources: Resources { cpus, memory }, compose: "compose.yml".into(), service: "job".into(), command: vec!["wrq".into(), "exec".into(), "/job".into(), "--engines".into(), "/opt/wrq".into()], sidecars: BTreeMap::new(), privileged_services: std::collections::BTreeSet::new(), freeze: false, rerun_on_loss: job.rerun_on_loss, scratch: true, image: None, tools: false, tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES, volumes: vec![], outputs: vec!["state".into()], env: wrq_core::JobEnv::default() },
        compose: format!("services:\n  job:\n    image: ghcr.io/martynovs/wrq-model-check:{}\n    pull_policy: missing\n    working_dir: /job\n", include_str!("../../../../docker.compose/model-check-image-tag").trim()),
        exec: ExecRequest { quint: Some(crate::QuintPrepare { model: input.configuration.clone().into(), module: job.module.clone(), init: job.init.clone(), step: job.step.clone(), invariants: job.invariants.clone(), temporal: job.temporal.clone(), constraint: job.constraint.clone() }), prior_levels: Vec::new(), prior_running_ms: 0, recovery: None, engine: job.engine, autosymmetry: true, spec: format!("{}_Quint", job.module), options: job.tlc_opts.clone(), cpus, memory_mib: admission.memory_mib, cap_secs: cap.as_secs(), disk_cap_bytes: size.disk_cap_mib.map(|mib| mib * 1024 * 1024), identity: input.identity.clone(), simulate: None, continue_on_error: false, coverage: None, env: BTreeMap::new() },
    })
}
