//! Container and image inspection and inventory.
//! Batches bounded reads and parses engine identity, labels and resource facts.

use super::{
    inventory_stopped, io, io_timed_out, output, require_engine, text, track_docker_progress,
    words, Arc, BTreeMap, BTreeSet, Command, Deserialize, Duration, Error, Ordering, Result,
    INVENTORY_BATCH, INVENTORY_PROGRESS, INVENTORY_STOP, PROGRESS, READ_BOUND,
};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Container {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    pub state: ContainerState,
    pub config: ContainerConfig,
    #[serde(skip)]
    pub kernel_oom: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ContainerState {
    pub running: bool,
    pub status: String,
    #[serde(default)]
    pub started_at: String,
    pub finished_at: String,
    #[serde(rename = "OOMKilled")]
    pub oom: bool,
    pub exit_code: i32,
    pub error: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ContainerConfig {
    #[serde(default)]
    pub stop_signal: Option<String>,
    pub labels: std::collections::BTreeMap<String, String>,
    pub working_dir: String,
}

/// Labels from one running container in this runner's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningJob {
    pub(crate) id: String,
    pub(crate) job: String,
    pub(crate) service: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) name: String,
}

/// Full ids and labels of this runner's running containers, in one listing.
pub(crate) fn running_jobs(runner: &str) -> Result<Vec<RunningJob>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let items = engine
            .list_containers(false, Duration::from_secs(READ_BOUND))
            .map_err(|error| Error::Docker(error.to_string()))?;
        let mut jobs = Vec::new();
        for item in items {
            let labels = item
                .get("Labels")
                .or_else(|| item.pointer("/Config/Labels"))
                .and_then(serde_json::Value::as_object);
            let Some(labels) = labels else {
                continue;
            };
            if labels.get("wrq.runner").and_then(serde_json::Value::as_str) != Some(runner) {
                continue;
            }
            let Some(id) = item.get("Id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let job = labels
                .get("wrq.job")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let label_opt = |key: &str| {
                labels
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            };
            let name = item
                .get("Names")
                .and_then(serde_json::Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(serde_json::Value::as_str)
                .or_else(|| item.get("Name").and_then(serde_json::Value::as_str))
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_owned();
            jobs.push(RunningJob {
                id: id.to_owned(),
                job,
                service: label_opt("com.docker.compose.service"),
                kind: label_opt("wrq.kind"),
                name,
            });
        }
        return Ok(jobs);
    }
    let mut args = words(&[
        "container",
        "ls",
        "--no-trunc",
        "--format",
        "{{.ID}}\t{{.Label \"wrq.job\"}}\t{{.Label \"com.docker.compose.service\"}}\t{{.Label \"wrq.kind\"}}\t{{.Names}}",
        "--filter",
    ]);
    args.push(format!("label=wrq.runner={runner}"));
    Ok(parse_running_jobs(&text(&args)?))
}

pub(crate) fn parse_running_jobs(output: &str) -> Vec<RunningJob> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.to_owned();
            let job = fields.next()?.to_owned();
            let optional = |value: &str| (!value.is_empty()).then(|| value.to_owned());
            let service = optional(fields.next()?);
            let kind = optional(fields.next()?);
            let name = fields.next()?.trim_start_matches('/').to_owned();
            Some(RunningJob {
                id,
                job,
                service,
                kind,
                name,
            })
        })
        .collect()
}

/// A direct inspection distinguishes a daemon-confirmed absence from an unreadable container.
pub(crate) enum Seen {
    Present(Container),
    Absent { confirmed: bool },
    Unknown(Error),
}

pub(crate) fn inspect_one(id: &str) -> Seen {
    inspect_one_within(id, Duration::from_secs(READ_BOUND))
}

/// Keep the raw inspection for callers that need fields beyond `Container`, such as mounts.
pub(crate) fn inspect_container_output(id: &str, bound: Duration) -> Result<Option<Vec<u8>>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        return match engine.inspect_container(id, bound) {
            Ok(Some(body)) => {
                let mut array = Vec::with_capacity(body.len() + 2);
                array.push(b'[');
                array.extend_from_slice(&body);
                array.push(b']');
                Ok(Some(array))
            }
            Ok(None) => {
                eprintln!("wrq: container {id} already gone");
                Ok(None)
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::TimedOut {
                    return Err(Error::Io(error));
                }
                let err = Error::Docker(format!("container inspect {id}: {error}"));
                if object_missing("container", id, &err) {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        };
    }
    let output = output(
        Command::new("docker").args(["container", "inspect", id]),
        bound,
    )
    .map_err(|error| Error::Docker(format!("docker container inspect {id}: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        if [
            format!("Error: No such container: {id}"),
            format!("Error response from daemon: No such container: {id}"),
            // Podman forwards the lookup or state refresh error, including the requested ID.
            format!("Error response from daemon: no container with name or ID \"{id}\" found: no such container"),
            format!("Error response from daemon: no container with ID {id} found in database: no such container"),
            format!("Error response from daemon: container {id} does not exist in database: no such container"),
        ]
        .iter()
        .any(|missing| message.eq_ignore_ascii_case(missing))
        {
            eprintln!("wrq: container {id} already gone");
            return Ok(None);
        }
        return Err(Error::Docker(format!(
            "docker container inspect {id}: {message}"
        )));
    }
    Ok(Some(output.stdout))
}

pub(crate) fn inspect_one_within(id: &str, bound: Duration) -> Seen {
    let bytes = match inspect_container_output(id, bound) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Seen::Absent { confirmed: true },
        Err(error) => return Seen::Unknown(error),
    };
    match serde_json::from_slice::<Vec<Container>>(&bytes) {
        Ok(mut containers)
            if containers.len() == 1
                && containers
                    .first()
                    .is_some_and(|container| container.id == id) =>
        {
            Seen::Present(containers.remove(0))
        }
        Ok(_) => Seen::Unknown(Error::Docker(format!(
            "docker container inspect {id}: unexpected response"
        ))),
        Err(error) => Seen::Unknown(error.into()),
    }
}

pub(crate) fn inspect(ids: &[String]) -> Result<Vec<Container>> {
    inspect_with_context(ids, None)
}

pub(crate) fn inspect_with_context(
    ids: &[String],
    preparation: Option<&str>,
) -> Result<Vec<Container>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let engine = require_engine()?;
    let bound = Duration::from_secs(READ_BOUND);
    let mut containers = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(bytes) = engine.inspect_container(id, bound).map_err(|error| {
            if preparation.is_some() && io_timed_out(&error) {
                Error::Io(error)
            } else {
                Error::Docker(error.to_string())
            }
        })? {
            containers.push(serde_json::from_slice(&bytes)?);
        }
    }
    Ok(containers)
}

/// An image's full id, references and inspected labels.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ImageInfo {
    pub id: String,
    pub size: u64,
    pub created: Option<String>,
    pub repo_tags: Vec<String>,
    pub repo_digests: Vec<String>,
    pub labels: BTreeMap<String, String>,
}

impl ImageInfo {
    pub(crate) fn configured(&self, names: &[String]) -> bool {
        names.iter().any(|name| {
            let name = local_image_name(name);
            let id = self.id.trim_start_matches("sha256:");
            let prefix = name.trim_start_matches("sha256:");
            name == self.id
                || (prefix.len() >= 12
                    && prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && id.starts_with(prefix))
                || self
                    .repo_digests
                    .iter()
                    .any(|digest| local_image_name(digest) == name)
                || self.repo_tags.iter().any(|tag| {
                    let tag = local_image_name(tag);
                    tag == name || tag.strip_suffix(":latest") == Some(name)
                })
        })
    }
}

pub(crate) fn local_image_name(name: &str) -> &str {
    name.strip_prefix("localhost/").unwrap_or(name)
}

/// Outcome of removing an image by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageRemoval {
    Removed,
    NotFound,
}

pub(super) fn engine_list_images(
    engine: Arc<dyn crate::engine::container_engine::ContainerEngine>,
    bound: Duration,
) -> Result<Vec<serde_json::Value>> {
    if inventory_stopped() {
        return Err(Error::Cancelled);
    }
    if let Some(stop) = INVENTORY_STOP.with_borrow(Clone::clone) {
        let progress = PROGRESS.with_borrow(Clone::clone);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(track_docker_progress(progress, || {
                engine.list_images(bound)
            }));
        });
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(res) => return res.map_err(|error| Error::Docker(error.to_string())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Docker("list_images thread disconnected".into()));
                }
            }
        }
    }
    engine
        .list_images(bound)
        .map_err(|error| Error::Docker(error.to_string()))
}

// Keep literal references as well: inventory can see a tag published after resolution.
pub(super) fn list_by_labels_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    kind: &str,
    required: &[(&str, &str)],
) -> Result<Vec<String>> {
    let bound = Duration::from_secs(READ_BOUND);
    let (items, id_key, labels_ptr) = match kind {
        "container" => (
            engine
                .list_containers(true, bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Id",
            "/Config/Labels",
        ),
        "volume" => (
            engine
                .list_volumes(bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Name",
            "/Labels",
        ),
        "network" => (
            engine
                .list_networks(bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Id",
            "/Labels",
        ),
        "image" => (
            match crate::engine::container_engine::active_engine() {
                Some(arc) => engine_list_images(arc, bound)?,
                None => engine
                    .list_images(bound)
                    .map_err(|error| Error::Docker(error.to_string()))?,
            },
            "Id",
            "/Config/Labels",
        ),
        _ => return Err(Error::Docker(format!("unsupported list kind: {kind}"))),
    };
    let mut out = Vec::new();
    for item in items {
        let labels = item
            .pointer(labels_ptr)
            .or_else(|| item.get("Labels"))
            .and_then(serde_json::Value::as_object);
        let matches = required.iter().all(|(k, v)| {
            labels
                .and_then(|map| map.get(*k))
                .and_then(serde_json::Value::as_str)
                == Some(*v)
        });
        if matches {
            if let Some(id) = item.get(id_key).and_then(serde_json::Value::as_str) {
                out.push(id.to_owned());
            }
        }
    }
    Ok(out)
}

pub(crate) fn configured_image_references(names: &[String]) -> Result<Vec<String>> {
    let mut protected = names.to_vec();
    protected.extend(inspect_images(names)?.into_iter().map(|image| image.id));
    Ok(protected)
}

pub(crate) fn inspect_images(references: &[String]) -> Result<Vec<ImageInfo>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let bound = Duration::from_secs(READ_BOUND);
        let mut raw = Vec::new();
        for reference in references {
            if let Some(found) = engine
                .inspect_image(reference, bound)
                .map_err(|error| Error::Docker(error.to_string()))?
            {
                raw.push(found);
            }
        }
        let json = serde_json::to_string(&raw).map_err(|error| Error::Docker(error.to_string()))?;
        return parse_image_inspection(&json)
            .map_err(|_invalid_json| Error::Docker("invalid image inspection JSON".into()));
    }
    inspect_inventory("image", references, |refs| {
        parse_image_inspection(&inventory_text("image", &[], refs)?)
            .map_err(|_invalid_json| Error::Docker("invalid image inspection JSON".into()))
    })
}

pub(super) fn inventory_text(kind: &str, flags: &[&str], ids: &[String]) -> Result<String> {
    let out = output(
        Command::new("docker")
            .args([kind, "inspect"])
            .args(flags)
            .args(ids),
        Duration::from_secs(READ_BOUND),
    )
    .map_err(|error| Error::Docker(error.to_string()))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    if inventory_not_found(kind, &String::from_utf8_lossy(&out.stderr)) {
        return Err(Error::Docker(format!("no such {kind}")));
    }
    Err(Error::Docker(out.status.to_string()))
}

pub(crate) fn inspect_inventory<T>(
    kind: &str,
    ids: &[String],
    mut inspect: impl FnMut(&[String]) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    let batches = ids.chunks(INVENTORY_BATCH.get().get());
    let total = batches.len();
    let mut records = Vec::new();
    for (index, batch) in (1..=total).zip(batches) {
        INVENTORY_PROGRESS.with_borrow(|progress| {
            if let Some(progress) = progress {
                let _sent = progress.send((index, total));
            }
        });
        records.extend(inspect_batch(kind, batch, &mut inspect).map_err(|error| {
            Error::Docker(format!(
                "docker {kind} inspect batch {index} of {total} (first ID {}): {error}",
                batch.first().expect("nonempty inspection batch")
            ))
        })?);
    }
    Ok(records)
}

pub(super) fn inspect_batch<T>(
    kind: &str,
    ids: &[String],
    inspect: &mut impl FnMut(&[String]) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    match inspect(ids).or_else(|_| inspect(ids)) {
        Ok(records) => Ok(records),
        Err(Error::Docker(message)) if inventory_not_found(kind, &message) => {
            // Engines need not return usable partial output for a vanished id. Split only
            // failed batches; reaching a single missing id preserves the old skip rule.
            if ids.len() > 1 {
                let (left, right) = ids.split_at(ids.len() / 2);
                let mut records = inspect_batch(kind, left, inspect)?;
                records.extend(inspect_batch(kind, right, inspect)?);
                Ok(records)
            } else {
                if let Some(id) = ids.first() {
                    eprintln!("wrq: {kind} {id} already gone");
                }
                Ok(Vec::new())
            }
        }
        Err(error) => Err(error),
    }
}

pub(super) fn inventory_not_found(kind: &str, message: &str) -> bool {
    if kind == "image" {
        image_not_found(message)
    } else {
        message.to_lowercase().contains("no such container")
    }
}

pub(crate) fn object_missing(kind: &str, id: &str, error: &Error) -> bool {
    let Error::Docker(message) = error else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    let id_lower = id.to_ascii_lowercase();
    let missing = message.contains(&format!("no such {kind}"))
        || (kind == "image" && image_not_found(&message))
        || (kind == "network" && message.contains(&format!("network {id_lower} not found")));
    if missing {
        eprintln!("wrq: {kind} {id} already gone: {}", message.trim());
    }
    missing
}

// These daemon replies reject removal synchronously. Unknown errors (including a CLI
// timeout) do not establish that the daemon is done with this reusable name.
pub(crate) fn volume_in_use(name: &str, error: &Error) -> bool {
    let Error::Docker(message) = error else {
        return false;
    };
    message.contains(&format!("remove {name}: volume is in use - ["))
        || message.contains(&format!(
            "volume {name} is being used by the following container(s):"
        ))
}

pub(crate) fn image_not_found(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("no such image") || message.contains("image not known")
}

pub(crate) fn parse_image_inspection(output: &str) -> Result<Vec<ImageInfo>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Created {
        Text(String),
        Epoch(i64),
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        id: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        created: Option<Created>,
        repo_tags: Option<Vec<String>>,
        #[serde(default)]
        repo_digests: Option<Vec<String>>,
        #[serde(default)]
        labels: Option<BTreeMap<String, String>>,
        #[serde(default)]
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        labels: Option<BTreeMap<String, String>>,
    }
    let records: Vec<Record> = serde_json::from_str(output)?;
    Ok(records
        .into_iter()
        .map(|r| {
            let created = r.created.map(|c| match c {
                Created::Text(s) => s,
                Created::Epoch(secs) => chrono::DateTime::from_timestamp(secs, 0)
                    .map_or_else(|| secs.to_string(), |dt| dt.to_rfc3339()),
            });
            let labels = r
                .config
                .and_then(|c| c.labels)
                .or(r.labels)
                .unwrap_or_default();
            ImageInfo {
                id: r.id,
                size: r.size,
                created,
                repo_tags: r
                    .repo_tags
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|tag| tag != "<none>:<none>")
                    .collect(),
                repo_digests: r.repo_digests.unwrap_or_default(),
                labels,
            }
        })
        .collect())
}

pub(crate) fn container_image_references<'a>(
    lines: impl Iterator<Item = &'a str>,
    resolve: impl FnOnce(&[String]) -> Result<Vec<String>>,
) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        #[serde(default)]
        image: Option<String>,
        #[serde(default, rename = "ImageID")]
        image_id: Option<String>,
        #[serde(default)]
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        #[serde(default)]
        image: Option<String>,
    }
    let mut used = BTreeSet::new();
    let mut names = BTreeSet::new();
    for line in lines {
        let record: Record = serde_json::from_str(line)?;
        if let Some(image_id) = record.image_id.filter(|s| !s.is_empty()) {
            used.insert(image_id);
        }
        if let Some(image) = record.image.filter(|s| !s.is_empty()) {
            if !image.starts_with("sha256:") {
                names.insert(image.clone());
            }
            used.insert(image);
        }
        if let Some(image) = record
            .config
            .and_then(|c| c.image)
            .filter(|s| !s.is_empty())
        {
            names.insert(image);
        }
    }
    let names: Vec<_> = names.into_iter().collect();
    used.extend(resolve(&names)?);
    used.extend(names);
    Ok(used)
}

#[cfg(test)]
pub(crate) fn parse_container_images(output: &str) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        image: String,
    }
    output
        .lines()
        .map(|line| {
            serde_json::from_str::<Record>(line)
                .map(|record| record.image)
                .map_err(Into::into)
        })
        .collect()
}
