//! Forge-neutral control of labelled CI containers. Forgejo supplies the first implementation.

use crate::{
    docker,
    runner::{Result, Runner},
    stats::Reading,
};
use wrq_core::{COMPONENT_CI_TASK, LABEL_COMPONENT};

/// Operations needed by CI pool management. A missing task has no containers and is a no-op.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "pool management calls these operations in the following steps"
    )
)]
pub(crate) trait CiContainerControl {
    fn containers(&self, job: &str) -> Result<Vec<String>>;
    fn update(&self, job: &str, cpuset: &str, cpus: u32) -> Result<()>;
    fn update_cpuset(&self, job: &str, cpuset: &str) -> Result<()>;
    /// Whether at least one task container was paused or already observed paused.
    fn freeze(&self, job: &str) -> Result<bool>;
    fn unfreeze(&self, job: &str) -> Result<()>;
    fn sample(&self, job: &str, runner: &Runner) -> Result<Vec<(String, Reading)>>;
}

pub(crate) struct ForgejoControl<'a> {
    instance: &'a str,
    host: &'a str,
}
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "pool management constructs this control in a following step"
    )
)]
impl<'a> ForgejoControl<'a> {
    pub(crate) fn new(instance: &'a str, host: &'a str) -> Self {
        Self { instance, host }
    }
    fn command(&self, job: &str, mut args: Vec<String>) -> Result<()> {
        let ids = self.containers(job)?;
        if !ids.is_empty() {
            args.extend(ids);
            docker::command(&args)?;
        }
        Ok(())
    }

    fn switch(&self, job: &str, verb: &str, from: &str, to: &str) -> Result<bool> {
        switch_ids(
            &self.containers(job)?,
            verb,
            from,
            to,
            &mut |id| state_from_seen(id, docker::inspect_one(id)),
            &mut |verb, id| docker::command(&docker::words(&[verb, id])).map(|_| ()),
        )
    }
}

pub(crate) fn state_from_seen(id: &str, seen: docker::Seen) -> Result<Option<String>> {
    match seen {
        docker::Seen::Present(container) => Ok(Some(container.state.status)),
        docker::Seen::Absent { confirmed: true } => Ok(None),
        docker::Seen::Absent { confirmed: false } => Err(crate::Error::Docker(format!(
            "container {id} absence unconfirmed"
        ))),
        docker::Seen::Unknown(error) => Err(error),
    }
}

pub(crate) fn switch_ids(
    ids: &[String],
    verb: &str,
    from: &str,
    to: &str,
    inspect: &mut dyn FnMut(&str) -> Result<Option<String>>,
    command: &mut dyn FnMut(&str, &str) -> Result<()>,
) -> Result<bool> {
    let mut already = false;
    let mut changed: Vec<&str> = Vec::new();
    for id in ids {
        let result: Result<()> = match inspect(id) {
            Ok(Some(state)) if state == from => match command(verb, id) {
                Ok(()) => {
                    changed.push(id);
                    continue;
                }
                Err(error) => match inspect(id) {
                    Ok(Some(state)) if state == to => {
                        changed.push(id);
                        continue;
                    }
                    Ok(Some(state)) if state == from => Err(error),
                    Ok(_) => continue,
                    Err(inspect_error) => {
                        changed.push(id);
                        Err(crate::Error::Docker(format!(
                            "{error}; container {id} state indeterminate: {inspect_error}"
                        )))
                    }
                },
            },
            Ok(state) => {
                already |= state.as_deref() == Some(to);
                continue;
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            let reverse = if verb == "pause" { "unpause" } else { "pause" };
            let mut failures = Vec::new();
            for prior in changed.iter().rev() {
                match inspect(prior) {
                    Ok(Some(state)) if state == to => {
                        if let Err(failure) = command(reverse, prior) {
                            failures.push(format!("container {prior}: {failure}"));
                        }
                    }
                    Ok(_) => {}
                    Err(failure) => {
                        failures.push(format!("container {prior} state indeterminate: {failure}"));
                    }
                }
            }
            return if failures.is_empty() {
                Err(error)
            } else {
                Err(crate::Error::Docker(format!(
                    "{error}; rollback failed: {}",
                    failures.join("; ")
                )))
            };
        }
    }
    Ok(already || !changed.is_empty())
}
impl CiContainerControl for ForgejoControl<'_> {
    fn containers(&self, job: &str) -> Result<Vec<String>> {
        Ok(docker::owned_objects(
            &docker::Local,
            "container",
            self.instance,
            self.host,
            Some(job),
        )?
        .into_iter()
        .filter(|(_, labels)| {
            labels
                .get(LABEL_COMPONENT)
                .and_then(serde_json::Value::as_str)
                == Some(COMPONENT_CI_TASK)
        })
        .map(|(id, _)| id)
        .collect())
    }
    fn update(&self, job: &str, cpuset: &str, cpus: u32) -> Result<()> {
        self.command(
            job,
            docker::words(&[
                "update",
                "--cpuset-cpus",
                cpuset,
                "--cpus",
                &cpus.to_string(),
            ]),
        )
    }
    fn update_cpuset(&self, job: &str, cpuset: &str) -> Result<()> {
        self.command(job, docker::words(&["update", "--cpuset-cpus", cpuset]))
    }
    fn freeze(&self, job: &str) -> Result<bool> {
        self.switch(job, "pause", "running", "paused")
    }
    fn unfreeze(&self, job: &str) -> Result<()> {
        self.switch(job, "unpause", "paused", "running").map(|_| ())
    }
    fn sample(&self, job: &str, runner: &Runner) -> Result<Vec<(String, Reading)>> {
        let (readings, failure) = runner.sampled_job(job, &self.containers(job)?);
        Ok(if failure.is_none() {
            readings
        } else {
            Vec::new()
        })
    }
}
