//! Claim identity comes from the one-job daemon.
//! Demand comes from the claimed job, not the job that prompted the launch.
use super::{
    agent, ci_job_id, folded_labels, profile_for_labels, Gitea, JobRecord, LaunchPlan, SERVICE,
};
use crate::forgejo_job::CiProfile;
use anyhow::{Context, Result};
use wrq_core::{ForgejoConfig, JobId, Ledger};
use wrq_runner::{LogLine, Runner, Stream};

/// The task identified by the runner and sized from the claimed job's labels.
#[derive(Debug)]
pub struct VerifiedClaim {
    /// Numeric Gitea job ID.
    pub job_id: u64,
    /// Numeric Gitea task ID.
    pub task_id: u64,
    /// Repository that supplied the task.
    pub repository: String,
    /// Verified demand.
    pub profile: CiProfile,
}

impl LaunchPlan {
    /// Identify and size the task using the trusted daemon log, never task-container output.
    /// An empty result does not prove the registration is idle.
    pub fn verify_claim(
        &self,
        gitea: &Gitea,
        config: &ForgejoConfig,
        logs: &[LogLine],
    ) -> Result<Option<VerifiedClaim>> {
        let mut claim = None;
        for record in logs {
            if let Some(found) = task_started(record)? {
                anyhow::ensure!(
                    claim.is_none_or(|existing| existing == found),
                    "conflicting Gitea claims"
                );
                claim = Some(found);
            }
        }
        let Some((job_id, task_id, repository)) = claim else {
            return Ok(None);
        };
        let job: JobRecord = gitea.get(
            &agent(),
            &gitea.token()?,
            &format!("/repos/{repository}/actions/jobs/{job_id}"),
        )?;
        anyhow::ensure!(job.id == job_id, "Gitea claim job ID mismatch");
        anyhow::ensure!(
            job.labels.as_ref().is_some_and(|labels| !labels.is_empty()),
            "Gitea claim has no verified labels"
        );
        let job = job.queued()?;
        anyhow::ensure!(
            job.repository == repository,
            "Gitea claim repository mismatch"
        );
        let labels = folded_labels(&job.waiting.labels);
        let offered = folded_labels(&self.labels);
        anyhow::ensure!(
            labels.iter().all(|label| offered.contains(label)),
            "Gitea claim labels were not offered"
        );
        let (profile, _) = profile_for_labels(&labels, config).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            profile.cpus <= self.profile.cpus && profile.memory_mib <= self.profile.memory_mib,
            "Gitea claim exceeds the pre-claim demand"
        );
        Ok(Some(VerifiedClaim {
            job_id,
            task_id,
            repository: job.repository,
            profile,
        }))
    }

    /// Verify the live daemon's claim, apply its limits, then reattribute the ledger grant.
    /// The Docker attempt and socket retain the launch ID. A missing claim or a failed limit
    /// update leaves the original ledger grant intact. The caller persists the updated ledger.
    pub fn reconcile_claim(
        &self,
        gitea: &Gitea,
        config: &ForgejoConfig,
        runner: &Runner,
        ledger: &mut Ledger,
    ) -> Result<Option<VerifiedClaim>> {
        let launch_id = self.id();
        let logs = runner.logs(&launch_id)?;
        let Some(claim) = self.verify_claim(gitea, config, &logs)? else {
            return Ok(None);
        };
        let launch_job = JobId::new(&launch_id);
        let previous = ledger
            .running()
            .iter()
            .find(|grant| grant.id == launch_job)
            .context("missing Gitea launch reservation")?;
        let id = JobId::new(ci_job_id(&format!("gitea:{}", claim.job_id)));
        let grant = ledger
            .ci_claim_grant(previous, id, claim.profile.cpus, claim.profile.memory_mib)
            .context("verified Gitea demand does not fit its reservation")?;
        let ids = grant
            .tests_pool
            .as_ref()
            .map_or(grant.cpus.as_slice(), |share| &share.ids);
        let mut staged = ledger.clone();
        anyhow::ensure!(
            staged.reconcile_ci_admission(previous, grant.clone()),
            "Gitea claim reservation conflicts with another attempt"
        );
        runner.set_gitea_ci_limits(
            &launch_id,
            ids,
            claim.profile.cpus,
            claim.profile.memory_mib,
        )?;
        *ledger = staged;
        Ok(Some(claim))
    }
}

fn task_started(line: &LogLine) -> Result<Option<(u64, u64, &str)>> {
    if line.service != SERVICE || line.stream != Stream::Stderr || !line.newline {
        return Ok(None);
    }
    let Some(mut fields) = line
        .text
        .strip_prefix("time=\"")
        .and_then(|line| line.split_once('"'))
        .and_then(|(_, rest)| rest.strip_prefix(" level=info msg=\"task started\" "))
    else {
        return Ok(None);
    };
    let (mut job, mut task, mut repo) = (None, None, None);
    while !fields.is_empty() {
        let (key, rest) = fields.split_once('=').context("invalid Gitea task field")?;
        let (value, rest) = field_value(rest).context("invalid Gitea task field value")?;
        let unique = match key {
            "job_id" => job.replace(value).is_none(),
            "task_id" => task.replace(value).is_none(),
            "repository" => repo.replace(value).is_none(),
            _ => true,
        };
        anyhow::ensure!(unique, "duplicate Gitea task identity field");
        fields = rest;
    }
    let id = |value: Option<&str>| {
        value
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v != 0)
    };
    let repo = repo.filter(|repo| {
        repo.split_once('/').is_some_and(|(owner, name)| {
            [owner, name].iter().all(|part| {
                !part.is_empty()
                    && !matches!(*part, "." | "..")
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
        })
    });
    Ok(Some((
        id(job).context("missing Gitea job ID")?,
        id(task).context("missing Gitea task ID")?,
        repo.context("invalid Gitea claim repository")?,
    )))
}

// Logrus quotes fields containing spaces. Never mistake text in such a field for an ID.
fn field_value(field: &str) -> Option<(&str, &str)> {
    if let Some(quoted) = field.strip_prefix('"') {
        let mut escaped = false;
        for (i, byte) in quoted.bytes().enumerate() {
            if byte == b'"' && !escaped {
                let (value, rest) = quoted.split_at_checked(i)?;
                let rest = rest.strip_prefix('"')?;
                return (rest.is_empty() || rest.starts_with(' '))
                    .then(|| (value, rest.trim_start()));
            }
            escaped = byte == b'\\' && !escaped;
        }
        None
    } else {
        let (value, rest) = field.split_once(' ').unwrap_or((field, ""));
        Some((value, rest.trim_start()))
    }
}
