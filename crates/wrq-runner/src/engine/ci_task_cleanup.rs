//! Forge-agnostic cleanup of child task and step containers created by CI runners
//! (Forgejo, GitHub Actions, etc.) through the container API proxy.
//!
//! Discovers child containers by `wrq` task-owner labels and job network membership,
//! removes only attributable task containers before network teardown, and preserves
//! mount history without deleting reusable volumes whose ownership cannot be proved.
use crate::{
    docker, logs,
    model::{Attempt, CiTaskCleanup, CiTaskVolume},
    runner::{now, Result, Runner},
    EndReason, Outcome, Stream,
};
use std::collections::{BTreeMap, BTreeSet};
use wrq_core::{COMPONENT_CI_TASK, LABEL_COMPONENT, LABEL_JOB, LABEL_MANAGED};

const CLAIM_WARNING: &str = "Forgejo task may remain claimed; ";

impl Runner {
    /// Resume the saved cleanup before the job's labelled network is removed.
    pub(crate) fn cleanup_ci_tasks(&self, attempt: &mut Attempt) -> Result<()> {
        let Some(state) = &attempt.forgejo_cleanup else {
            return Ok(());
        };
        if !state.prepared {
            self.prepare_ci_task_cleanup(attempt)?;
        } else if state.no_task_reported.is_none() {
            // Preserve any contrary evidence before resuming removal of the listed containers.
            let reported = legacy_no_task_report(attempt, state);
            attempt
                .forgejo_cleanup
                .as_mut()
                .expect("cleanup exists")
                .no_task_reported = Some(reported);
            self.save(attempt)?;
        }
        self.remove_ci_task_containers(attempt)?;
        // The saved mount, name and CreatedAt cannot distinguish a replacement volume.
        // Leave these volumes to cleanup paths that can prove ownership independently.
        let state = attempt.forgejo_cleanup.as_mut().expect("cleanup exists");
        if !state.reported && !state.claim_refused && attempt.outcome != Some(Outcome::Passed) {
            let removed: Vec<_> = state
                .volumes
                .iter()
                .filter(|v| v.removed)
                .map(|v| v.name.as_str())
                .collect();
            let retained = state
                .volumes
                .iter()
                .filter(|v| !v.removed)
                .map(|v| {
                    format!(
                        "volume {} created {} last mounted by {}",
                        v.name, v.created_at, v.container
                    )
                })
                .collect::<Vec<_>>();
            let or_none = |list: String| {
                if list.is_empty() {
                    "none".to_owned()
                } else {
                    list
                }
            };
            let volumes = format!(
                "removed volumes: {}; retained volumes: {}",
                or_none(removed.join(", ")),
                or_none(retained.join("; "))
            );
            let prefix = if state.no_task_reported == Some(true) {
                "one-job reported no task received; ending this wrq job only; "
            } else {
                ""
            };
            let claim_warning = if attempt.source_worktree.starts_with("github:") {
                "GitHub Actions job may remain claimed; "
            } else {
                CLAIM_WARNING
            };
            state.reported = true;
            let service = attempt.service.clone();
            logs::append(
                attempt,
                vec![logs::LogLine {
                    sequence: 0,
                    newline: true,
                    timestamp_ms: now(),
                    service,
                    stream: Stream::Stderr,
                    text: format!("wrq: {prefix}{claim_warning}{volumes}; resources created before the first task container may remain"),
                }],
                0,
                0,
                self.config.log_cap,
            )?;
            self.save(attempt)?;
        }
        Ok(())
    }

    /// Stop the one-job and save task identities before removing their mount evidence.
    fn prepare_ci_task_cleanup(&self, attempt: &mut Attempt) -> Result<()> {
        let own: Vec<_> = docker::inspect(&self.resources(&attempt.id)?)?
            .into_iter()
            .filter(|container| container.state.running)
            .map(|container| container.id)
            .collect();
        if !own.is_empty() {
            let mut args = docker::words(&[
                "stop",
                "--time",
                &self.config.stop_grace.as_secs().to_string(),
            ]);
            args.extend(own);
            docker::command(&args)?;
        }
        let mut args = docker::words(&["container", "ls", "--all", "--quiet", "--no-trunc"]);
        for label in [
            format!("{LABEL_MANAGED}=true"),
            format!("{LABEL_COMPONENT}={COMPONENT_CI_TASK}"),
            format!("{LABEL_JOB}={}", attempt.id),
            format!("wrq.runner={}", self.instance),
        ] {
            args.extend(["--filter".to_owned(), format!("label={label}")]);
        }
        let labelled = docker::text(&args)?;
        let proxy_owned = docker::text(&docker::words(&[
            "container",
            "ls",
            "--all",
            "--quiet",
            "--no-trunc",
            "--filter",
            &format!(
                "label={}={}/{}",
                crate::container_api_proxy::TASK_OWNER_LABEL,
                self.instance,
                attempt.id
            ),
        ]))?;
        // The step container of a `uses: docker://` step gets no `container.options`, so it has no
        // labels: it is also taken when it is named for a task and on this job's network. Only a
        // labelled container's mounts are recorded in this task's report.
        let named = docker::text(&docker::words(&[
            "container",
            "ls",
            "--all",
            "--quiet",
            "--no-trunc",
            "--filter",
            "name=FORGEJO-ACTIONS-TASK-",
        ]))?;
        let network = format!("{}-default", attempt.project_name);
        let ids: BTreeSet<&str> = labelled
            .lines()
            .chain(proxy_owned.lines())
            .chain(named.lines())
            .collect();
        let mut containers = Vec::new();
        // Each named volume a labelled container mounts, with its last known container.
        let mut volumes = BTreeMap::new();
        for id in ids {
            // Another attempt's cleanup may remove a named task after this listing.
            let Some(bytes) = docker::inspect_container_output(
                id,
                std::time::Duration::from_secs(docker::READ_BOUND),
            )?
            else {
                continue;
            };
            let value: serde_json::Value = serde_json::from_slice(&bytes)?;
            let Some(container) = value.get(0) else {
                continue;
            };
            let Some(full_id) = container.get("Id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let is_labelled = labelled.lines().any(|line| line == full_id)
                || proxy_owned.lines().any(|line| line == full_id);
            if !is_labelled && !is_task_on(container, &network) {
                continue;
            }
            containers.push(full_id.to_owned());
            if !is_labelled {
                continue;
            }
            let container_name = container
                .get("Name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim_start_matches('/');
            for name in mounted_volumes(container) {
                if name != wrq_core::tools_volume::NAME {
                    volumes
                        .entry(name.to_owned())
                        .or_insert_with(|| container_name.to_owned());
                }
            }
        }
        let mut captured = Vec::new();
        for (name, container) in volumes {
            let info: serde_json::Value = serde_json::from_str(&docker::text(&docker::words(&[
                "volume", "inspect", &name,
            ]))?)?;
            let created_at = info
                .pointer("/0/CreatedAt")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            captured.push(CiTaskVolume {
                name,
                created_at,
                container,
                removable: false,
                removed: false,
            });
        }
        let (claim_refused, no_task_reported) = claim_evidence(attempt, containers.is_empty());
        let state = attempt.forgejo_cleanup.as_mut().expect("cleanup exists");
        state.claim_refused = claim_refused;
        state.no_task_reported = Some(no_task_reported);
        state.containers = containers;
        state.volumes = captured;
        state.prepared = true;
        self.save(attempt)
    }

    /// Remove task containers without implicitly deleting their volumes.
    fn remove_ci_task_containers(&self, attempt: &mut Attempt) -> Result<()> {
        while let Some(id) = attempt
            .forgejo_cleanup
            .as_ref()
            .and_then(|s| s.containers.last())
            .cloned()
        {
            let present = docker::text(&docker::words(&[
                "container",
                "ls",
                "--all",
                "--quiet",
                "--no-trunc",
            ]))?;
            if present.lines().any(|existing| existing == id) {
                docker::command(&docker::words(&["container", "rm", "--force", &id]))?;
            }
            let _removed = attempt
                .forgejo_cleanup
                .as_mut()
                .expect("cleanup exists")
                .containers
                .pop();
            self.save(attempt)?;
        }
        Ok(())
    }
}

fn claim_evidence(attempt: &Attempt, no_task_containers: bool) -> (bool, bool) {
    if no_task_containers && unclaimed_exit(attempt) {
        (claim_refusal(attempt), info_only_no_task(&attempt.log))
    } else {
        (false, false)
    }
}

fn unclaimed_exit(attempt: &Attempt) -> bool {
    attempt.outcome == Some(Outcome::Failed(2))
        && attempt
            .end
            .as_ref()
            .is_some_and(|end| end.reason == EndReason::Exited && end.exit_code == Some(2))
        && attempt.forgejo_task().is_none()
        && attempt.omitted == 0
        && attempt.truncated_lines == Some(0)
}

pub(crate) fn legacy_no_task_report(attempt: &Attempt, state: &CiTaskCleanup) -> bool {
    if !state.prepared
        || !state.containers.is_empty()
        || !state.volumes.is_empty()
        || !unclaimed_exit(attempt)
    {
        return false;
    }
    // The cleanup list can be empty because removal already ran. Only the retained
    // transcript supports local settlement; it cannot confirm a claim refusal.
    let log = match attempt.log.split_last() {
        Some((last, prior))
            if state.reported
                && one_job_stderr(last)
                && last
                    .text
                    .strip_prefix("wrq: ")
                    .is_some_and(|text| text.starts_with(CLAIM_WARNING)) =>
        {
            prior
        }
        _ => &attempt.log,
    };
    info_only_no_task(log)
}

fn info_only_no_task(log: &[logs::LogLine]) -> bool {
    let [.., launch, shutdown, exit] = log else {
        return false;
    };
    let info = |line: &logs::LogLine, message| {
        logrus_message(line, "info") == Some(message)
            || message_field(&line.text, "info") == Some(message)
    };
    [launch, shutdown, exit].into_iter().all(one_job_stderr)
        && info(launch, "single task poller launched")
        && info(shutdown, "single task poller is shutting down")
        && exit.text == "Error: no task received"
}

/// Runner v13.2.0 exits 2 both for an empty response and for a fetch fault. At trace
/// level every fetch fault logs between the request and the empty-result message.
fn claim_refusal(attempt: &Attempt) -> bool {
    let [.., request, reply, shutdown, complete, exit] = attempt.log.as_slice() else {
        return false;
    };
    claim_transcript([request, reply, shutdown, complete, exit])
}

fn claim_transcript(lines: [&logs::LogLine; 5]) -> bool {
    let [request, reply, shutdown, complete, exit] = lines;
    lines.into_iter().all(one_job_stderr)
        && exit.text == "Error: no task received"
        && logrus_message(shutdown, "info") == Some("single task poller is shutting down")
        && logrus_message(complete, "trace") == Some("all tasks have completed")
        && logrus_message(request, "trace")
            .and_then(|msg| msg.strip_prefix("single task poller asking client "))
            .and_then(|msg| msg.strip_suffix(" for a task"))
            .is_some_and(|address| {
                logrus_message(reply, "debug")
                    .and_then(|msg| msg.strip_prefix("single task poller received no task from "))
                    == Some(address)
            })
}

fn one_job_stderr(line: &logs::LogLine) -> bool {
    line.newline && line.service == "job" && line.stream == Stream::Stderr
}

fn logrus_message<'a>(line: &'a logs::LogLine, level: &str) -> Option<&'a str> {
    let (_, fields) = line.text.strip_prefix("time=\"")?.split_once("\" ")?;
    message_field(fields, level)
}

fn message_field<'a>(fields: &'a str, level: &str) -> Option<&'a str> {
    fields
        .strip_prefix("level=")?
        .strip_prefix(level)?
        .strip_prefix(" msg=\"")?
        .strip_suffix('"')
}

#[cfg(test)]
#[path = "tests/ci_task_cleanup_tests.rs"]
mod tests;

/// Whether an inspected container is named for a Forgejo task and attached to `network`.
fn is_task_on(container: &serde_json::Value, network: &str) -> bool {
    container
        .get("Name")
        .and_then(serde_json::Value::as_str)
        .is_some_and(docker::forgejo_task_name)
        && container
            .pointer("/NetworkSettings/Networks")
            .and_then(serde_json::Value::as_object)
            .is_some_and(|networks| networks.contains_key(network))
}

/// The names of the volumes (not binds) an inspected container mounts.
fn mounted_volumes(container: &serde_json::Value) -> BTreeSet<&str> {
    container
        .get("Mounts")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|mount| mount.get("Type").and_then(serde_json::Value::as_str) == Some("volume"))
        .filter_map(|mount| mount.get("Name").and_then(serde_json::Value::as_str))
        .collect()
}
