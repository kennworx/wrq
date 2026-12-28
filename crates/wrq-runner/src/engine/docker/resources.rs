//! Owned engine resources, project claims and removal.
//! Verifies current labels and prepared image claims before deleting resources.

use super::{
    command, create_named_volume, io_timed_out, object_missing, ok_empty_output, owned,
    preparation_output, preparation_timed_out, require_engine, text_within, words, Docker,
    Duration, Error, Result, CLAIM_ATTEMPTS, READ_BOUND,
};

/// Take `name` for a compose project by creating a volume of that name. Docker answers a volume that
/// exists with that volume, whoever made it, so the claim is the caller's only when the volume's
/// `wrq.runner` and `wrq.job` labels are the caller's: `false` when the name is another job's. The
/// volume carries the job's labels, so the job's cleanup removes it with the rest of its resources.
/// (A network would do as well but takes an address from Docker's small pool.)
pub(crate) fn claim_name(job: &str, name: &str, labels: &[(&str, &str)]) -> Result<bool> {
    let mut args = words(&["volume", "create"]);
    for (key, value) in labels {
        args.extend(["--label".into(), format!("{key}={value}")]);
    }
    args.push(name.into());
    // A daemon that refuses an existing name is read by the labels as well; one that is down fails
    // the inspection too, and the creation's fault is the one returned.
    claimed(
        || {
            let creation_fault =
                match create_named_volume(job, &format!("docker volume create {name}"), &args) {
                    Err(error) if preparation_timed_out(&error) => return Err(error),
                    result => result.err(),
                };
            volume_labels(name, Some(job)).map_err(|error| match creation_fault {
                Some(fault) if !preparation_timed_out(&error) => fault,
                _ => error,
            })
        },
        labels,
    )
}

/// The claim from the labels `ask` finds on the name's volume. The owner may remove its volume
/// between creation and inspection; then the volume is created again, a few times at most.
/// A preparation timeout has already been retried at the call boundary; stop on that fault.
pub(crate) fn claimed(
    mut ask: impl FnMut() -> Result<serde_json::Value>,
    labels: &[(&str, &str)],
) -> Result<bool> {
    let mut asked = ask();
    for _ in 1..CLAIM_ATTEMPTS {
        if asked.is_ok() || asked.as_ref().is_err_and(preparation_timed_out) {
            break;
        }
        asked = ask();
    }
    let owner = asked?;
    let mine = |key: &str| labels.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    Ok(["wrq.runner", "wrq.job"]
        .into_iter()
        .all(|key| owner.get(key).and_then(serde_json::Value::as_str) == mine(key)))
}

pub(crate) fn volume_labels(name: &str, preparation: Option<&str>) -> Result<serde_json::Value> {
    let engine = require_engine()?;
    let label = format!("docker volume inspect {name}");
    let mut found = None;
    let result = preparation_output(preparation, &label, || {
        found = engine.inspect_volume(name, Duration::from_secs(READ_BOUND))?;
        Ok(ok_empty_output())
    });
    result.map_err(|error| {
        if preparation.is_some() && io_timed_out(&error) {
            Error::Io(error)
        } else {
            Error::Docker(format!("docker volume inspect {name}: {error}"))
        }
    })?;
    match found {
        Some(entry) => Ok(entry.get("Labels").cloned().unwrap_or_default()),
        None => Err(Error::Docker(format!(
            "docker volume inspect {name}: Error: no such volume"
        ))),
    }
}

/// The labels of an inspected object, an image's `wrq.image.` labels under the names a container's
/// carry. `Null` when it has none.
pub(crate) fn labels_of(kind: &str, inspected: &serde_json::Value) -> serde_json::Value {
    let labels = if kind == "container" || kind == "image" {
        inspected.pointer("/0/Config/Labels")
    } else {
        inspected.pointer("/0/Labels")
    };
    match labels {
        Some(labels) if kind == "image" => serde_json::json!({
            "wrq.job": labels["wrq.image.job"],
            "wrq.created": labels["wrq.image.created"],
            "wrq.host": labels["wrq.image.host"],
            "wrq.runner": labels["wrq.image.runner"]
        }),
        Some(labels) => labels.clone(),
        None => serde_json::Value::Null,
    }
}

/// The objects of `kind` that this runner owns, with their labels: those the listing named whose own
/// inspected labels carry this runner's id and host (and, with a `job`, that job). A listing is not
/// trusted, and an object with no wrq label at all, another runner's or a legacy one without an id is
/// never in the result, so nothing here is removed, stopped or read by a name pattern or the host alone.
pub(crate) fn owned_objects(
    daemon: &dyn Docker,
    kind: &str,
    instance: &str,
    host: &str,
    job: Option<&str>,
) -> Result<Vec<(String, serde_json::Value)>> {
    let mut objects = Vec::new();
    for id in daemon.list_runner(kind, instance, job)? {
        let Some(labels) = inspected_labels(daemon, kind, &id)? else {
            continue;
        };
        if owned(Some(&labels), instance, host)
            && job.is_none_or(|job| labels.get("wrq.job").is_some_and(|value| value == job))
        {
            objects.push((id, labels));
        }
    }
    Ok(objects)
}

/// The labels of an object as it is now; none when it is gone between a listing and this inspect, so
/// not there to act on.
pub(crate) fn inspected_labels(
    daemon: &dyn Docker,
    kind: &str,
    id: &str,
) -> Result<Option<serde_json::Value>> {
    match daemon.inspect(kind, id) {
        Ok(inspected) => Ok(Some(labels_of(kind, &inspected))),
        Err(error) if object_missing(kind, id, &error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The ids of the objects of `kind` that a job's own processes made: those whose inspected labels say
/// `wrq.managed=true` and `wrq.ci.run=<job>`, the CI shim's label on whatever a test creates (the CI
/// recipes run under their wrq job id). They carry the labels of the test's runner, not of the job's,
/// so [`owned_objects`] never finds them. The job id is unique per submission, so the label is
/// ownership. A declared persistent volume is never in the result.
pub(crate) fn made_by_job(daemon: &dyn Docker, kind: &str, job: &str) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for id in daemon.list_label(kind, "wrq.ci.run", job)? {
        let Some(labels) = inspected_labels(daemon, kind, &id)? else {
            continue;
        };
        if job_made(&labels, job) {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(crate) fn job_made(labels: &serde_json::Value, job: &str) -> bool {
    let has = |key: &str, value: &str| labels.get(key).is_some_and(|label| label == value);
    has("wrq.ci.run", job) && has("wrq.managed", "true") && !has("wrq.persistent", "true")
}

/// The ids of [`owned_objects`].
pub(crate) fn owned_ids(
    daemon: &dyn Docker,
    kind: &str,
    instance: &str,
    host: &str,
    job: Option<&str>,
) -> Result<Vec<String>> {
    let objects = owned_objects(daemon, kind, instance, host, job)?;
    Ok(objects.into_iter().map(|(id, _)| id).collect())
}

/// Images keep their labels apart from the containers built from them.
pub(super) fn label_prefix(kind: &str) -> &'static str {
    if kind == "image" {
        "wrq.image"
    } else {
        "wrq"
    }
}

pub(super) fn ls(kind: &str, filters: &[String]) -> Result<Vec<String>> {
    let mut args = words(&[kind, "ls", "--quiet"]);
    for filter in filters {
        args.extend(words(&["--filter"]));
        args.push(filter.clone());
    }
    if kind == "container" {
        args.push("--all".into());
        args.push("--no-trunc".into());
    }
    if kind == "image" && !filters.is_empty() {
        args.push("--all".into());
    }
    if matches!(kind, "image" | "network") {
        args.push("--no-trunc".into());
    }
    let seconds = if cfg!(debug_assertions) && kind == "image" {
        std::env::var("WRQ_TEST_IMAGE_LIST_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(READ_BOUND)
    } else {
        READ_BOUND
    };
    let mut ids: Vec<String> = text_within(seconds, &args)?
        .lines()
        .map(str::to_owned)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub(crate) fn remove(kind: &str, id: &str) -> Result<()> {
    let mut args = words(&[kind, "rm"]);
    if kind == "container" {
        args.extend(words(&["--force", "--volumes"]));
    } else if kind == "image" {
        // Removing a child must not implicitly prune a configured parent.
        args.push("--no-prune".into());
    }
    args.push(id.into());
    command(&args)?;
    Ok(())
}

pub(crate) fn remove_image(id: &str, claims: &crate::Claims) -> Result<bool> {
    let engine = require_engine()?;
    remove_unused_image(id, || {
        Ok(claims
            .with_sweep_removal(id, || {
                match engine.delete_image(id, Duration::from_secs(READ_BOUND)) {
                    Ok(_) => Ok(true),
                    Err(error) => {
                        let err = Error::Docker(error.to_string());
                        if object_missing("image", id, &err) {
                            Ok(true)
                        } else {
                            image_removal_error(err)
                        }
                    }
                }
            })?
            .unwrap_or(false))
    })
}

pub(super) fn remove_unused_image_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    id: &str,
    remove: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    let bound = Duration::from_secs(READ_BOUND);
    let Some(image) = engine
        .inspect_image(id, bound)
        .map_err(|error| Error::Docker(error.to_string()))?
    else {
        return Ok(true);
    };
    if image
        .get("RepoTags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tags| tags.len() > 1)
    {
        return Ok(false);
    }
    let img_id = image
        .get("Id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(id);
    let containers = engine
        .list_containers(true, bound)
        .map_err(|error| Error::Docker(error.to_string()))?;
    let tags: Vec<&str> = image
        .get("RepoTags")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let in_use = containers.iter().any(|c| {
        c.get("ImageID").and_then(serde_json::Value::as_str) == Some(img_id)
            || c.get("Image").and_then(serde_json::Value::as_str) == Some(img_id)
            || c.get("Image")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|img| img == id || tags.contains(&img))
            || c.pointer("/Config/Image")
                .and_then(serde_json::Value::as_str)
                == Some(id)
    });
    if in_use {
        return Ok(false);
    }
    remove()
}

pub(crate) fn remove_unused_image(id: &str, remove: impl FnOnce() -> Result<bool>) -> Result<bool> {
    let engine = require_engine()?;
    remove_unused_image_via_engine(engine.as_ref(), id, remove)
}

pub(crate) fn image_removal_refused(error: &Error) -> bool {
    matches!(error, Error::Docker(message) if message.contains("dependent child images")
        || message.contains("image is in use by a container")
        || (message.contains("conflict: unable to delete")
            && (message.contains("image is being used by running container ")
                || message.contains("image is being used by stopped container ")))
        || message.contains("referenced in multiple repositories")
        || message.contains("by ID with more than one tag")
        || message.contains("by digest with more than one tag"))
}

pub(crate) fn image_removal_error(error: Error) -> Result<bool> {
    if image_removal_refused(&error) {
        Ok(false)
    } else {
        Err(error)
    }
}
