use crate::{Coordinator, Job, Store};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, thread, time::Duration};
use wrq_core::{ForgejoConfig, JobId};
use wrq_runner::{Attempt, Outcome, Phase};

pub(crate) type Pending = BTreeMap<String, thread::JoinHandle<Result<Attempt>>>;

impl<S: Store> Coordinator<S> {
    pub(crate) fn await_forgejo(&mut self, id: &str, attempt: Attempt) -> Result<()> {
        let job = self.state.jobs.get(id).context("unknown Forgejo job")?;
        self.forgejo_ends.insert(
            id.to_owned(),
            self.forge.read_outcome(&self.state, job, attempt),
        );
        // Cleanup is already durable on the runner; a restart can re-read it. While Forgejo
        // answers, keep the job live but do not keep its CPU or memory reservation.
        self.state.finish(&JobId::new(id));
        if let Some(job) = self.state.jobs.get_mut(id) {
            job.cleaning_up = true;
        }
        self.unsaved = true;
        Ok(())
    }

    pub(crate) fn pollable_jobs(&self) -> impl Iterator<Item = &Job> {
        self.state.jobs.values().filter(|job| {
            !matches!(job.phase, Phase::Queued | Phase::Ended | Phase::Paused)
                && !self.forgejo_ends.contains_key(&job.id)
        })
    }

    pub(crate) fn collect_forgejo_ends(&mut self) -> Result<()> {
        let ready: Vec<_> = self
            .forgejo_ends
            .iter()
            .filter(|(_, task)| task.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ready {
            if let Some(task) = self.forgejo_ends.remove(&id) {
                self.observed(&id, Ok(crate::service::join(task)?), false)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn read_outcome(
    config: Option<ForgejoConfig>,
    job: &Job,
    attempt: Attempt,
) -> thread::JoinHandle<Result<Attempt>> {
    let task = identity(job, &attempt);
    wrq_runner::spawn_named("ci-conclusion", move || {
        Ok(settle(
            attempt,
            task,
            config.as_ref(),
            Duration::from_secs(5),
        ))
    })
}

fn identity(job: &Job, attempt: &Attempt) -> Result<(u64, String)> {
    let (id, project) = attempt
        .forgejo_task()
        .context("one-job did not log a Forgejo task id and repository")?;
    if let Some(source) = job
        .forgejo
        .as_ref()
        .filter(|source| source.resolved_repository)
    {
        anyhow::ensure!(
            source.project.eq_ignore_ascii_case(project),
            "one-job repository does not match Forgejo job source"
        );
    }
    Ok((id, project.to_owned()))
}

pub(crate) fn settle(
    mut attempt: Attempt,
    task: Result<(u64, String)>,
    config: Option<&ForgejoConfig>,
    retry: Duration,
) -> Attempt {
    let exit = attempt
        .end
        .as_ref()
        .and_then(|end| end.exit_code)
        .map_or_else(|| "exit unknown".to_owned(), |code| format!("exit {code}"));
    if attempt.forgejo_claim_refused() {
        attempt.outcome = Some(Outcome::Cancelled);
        attempt.diagnostics.push(format!(
            "Forgejo claim refused: no task returned for this handle; one-job {exit}"
        ));
        return attempt;
    }
    if attempt.forgejo_no_task_reported() {
        attempt.outcome = Some(Outcome::Cancelled);
        attempt.diagnostics.push(format!(
            "One-job reported no task received without a confirmed claim refusal; one-job {exit}"
        ));
        return attempt;
    }
    let conclusion = task.and_then(|(id, project)| {
        let config = config.context("Forgejo configuration is unavailable")?;
        read_conclusion(config, &project, id, retry)
            .map(|result| (id, result))
            .with_context(|| format!("forgejo task {id}"))
    });
    match conclusion {
        Ok((id, (status, outcome))) => {
            attempt.outcome = Some(outcome);
            attempt
                .diagnostics
                .push(format!("forgejo task {id}: {status}; one-job {exit}"));
        }
        Err(error) => {
            let local = match &attempt.outcome {
                Some(Outcome::Error(reason)) => format!("; runner: {reason}"),
                _ => String::new(),
            };
            attempt.outcome = Some(Outcome::Error(format!("{error:#}; one-job {exit}{local}")));
        }
    }
    attempt
}

#[derive(Deserialize)]
struct TaskList {
    workflow_runs: Vec<Task>,
}

#[derive(Deserialize)]
struct Task {
    id: u64,
    status: String,
}

fn read_conclusion(
    config: &ForgejoConfig,
    project: &str,
    id: u64,
    retry: Duration,
) -> Result<(&'static str, Outcome)> {
    let mut page = 1;
    let mut result = Err(anyhow::anyhow!("task not found"));
    for read in 0..3 {
        if read != 0 {
            thread::sleep(retry);
        }
        let base = config.api_url.trim_end_matches('/');
        let url = format!("{base}/repos/{project}/actions/tasks?page={page}&limit=50");
        result = crate::forgejo::metadata(&url, Path::new(&config.token_file)).and_then(|value| {
            let tasks: TaskList =
                serde_json::from_value(value).context("invalid Forgejo tasks response")?;
            if let Some(task) = tasks.workflow_runs.iter().find(|task| task.id == id) {
                return match task.status.as_str() {
                    "success" => Ok(("success", Outcome::Passed)),
                    "failure" => Ok(("failure", Outcome::Failed(1))),
                    "cancelled" => Ok(("cancelled", Outcome::Cancelled)),
                    _ => anyhow::bail!("task has no supported terminal conclusion"),
                };
            }
            if tasks.workflow_runs.len() == 50 {
                page += 1;
            }
            anyhow::bail!("task not found")
        });
        if result.is_ok() {
            break;
        }
    }
    result
}

pub(crate) fn needs_conclusion(job: &Job, attempt: &Attempt) -> bool {
    job.is_ci() && attempt.phase == Phase::Ended && attempt.cleaned
}
