//! The engine's bounded, disposable log files, separate from the retained attempt log.

use crate::{
    docker::{self, Docker},
    runner::{valid_id, Error, IoContext, Result, Runner},
    Attempt,
};
use serde_norway::{
    value::{Tag, TaggedValue},
    Mapping, Value,
};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_SIZE: u64 = wrq_core::ENGINE_LOG_CAP_MIB << 20;

pub(crate) type Generation = (u64, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Logging {
    JsonFile,
    Tmpfs,
}

#[derive(Default)]
pub(crate) struct JobLogs {
    // The host directory and its bind mount into the runner.
    host: PathBuf,
    root: Option<PathBuf>,
    refused: AtomicBool,
}

impl JobLogs {
    pub(crate) fn open(instance: &str, host: &Path) -> Result<Self> {
        let mount = std::env::var_os("WRQ_JOB_LOG_MOUNT")
            .map_or_else(|| PathBuf::from("/run/wrq-job-logs"), PathBuf::from);
        let root = if mount.try_exists()? {
            let mounted_host = std::env::var_os("WRQ_JOB_LOG_HOST_DIR")
                .map_or_else(|| wrq_core::LogPolicy::default().dir, PathBuf::from);
            if mounted_host != host {
                return Err(Error::Invalid("logs.dir differs from the runner's mounted engine log directory; refresh the runner unit".into()));
            }
            let root = mount.join(instance);
            crate::scratch_dirs::directory(&root).at("open job log directory", &root)?;
            Some(root)
        } else {
            None // Old units and engines without the host mount keep json-file.
        };
        Ok(Self {
            host: host.into(),
            root,
            refused: AtomicBool::new(false),
        })
    }

    pub(crate) fn override_logging(
        &self,
        doc: &mut Value,
        instance: &str,
        id: &str,
    ) -> Result<Logging> {
        if self.root.is_some() && !self.refused.load(Ordering::Relaxed) {
            let path = self.host.join(instance).join(id);
            set_logging(doc, id, Some(&path.to_string_lossy()))?;
            Ok(Logging::Tmpfs)
        } else {
            set_logging(doc, id, None)?;
            Ok(Logging::JsonFile)
        }
    }

    pub(crate) fn prepare(&self, id: &str, logging: Logging) -> Result<()> {
        if let Some(root) = self.root.as_ref().filter(|_| logging == Logging::Tmpfs) {
            valid_id(id)?;
            let path = root.join(id);
            crate::scratch_dirs::directory(&path).at("prepare job log directory", &path)?;
        }
        Ok(())
    }

    pub(crate) fn read<T>(
        &self,
        id: &str,
        service: &str,
        mut read: impl FnMut(Option<Generation>) -> T,
    ) -> Result<Option<(bool, T)>> {
        let Some((root, service)) = self
            .root
            .as_ref()
            .zip(crate::scratch_dirs::component(service).ok())
        else {
            return Ok(Some((false, read(None))));
        };
        valid_id(id)?;
        let path = root.join(id).join(format!("{id}-{service}.log"));
        Ok(read_stable(&path, read).at("identify engine log", &path)?)
    }

    pub(crate) fn bytes(&self, id: &str) -> Result<Option<u64>> {
        let Some(root) = &self.root else {
            return Ok(None);
        };
        valid_id(id)?;
        let path = root.join(id);
        let Some(entries) = optional(fs::read_dir(&path)).at("list engine log files", &path)?
        else {
            return Ok(None);
        };
        let mut bytes = None::<u64>;
        for entry in entries {
            if let Some(meta) = optional(entry?.metadata())?.filter(fs::Metadata::is_file) {
                bytes = Some(bytes.unwrap_or(0).saturating_add(meta.len()));
            }
        }
        Ok(bytes)
    }

    pub(crate) fn release(&self, id: &str) -> Result<()> {
        if let Some(root) = &self.root {
            valid_id(id)?;
            remove(&root.join(id))?;
        }
        Ok(())
    }

    pub(crate) fn sweep(&self, mut discard: impl FnMut(&str) -> Result<()>) -> Result<()> {
        if let Some(root) = &self.root {
            for entry in fs::read_dir(root).at("list job log directory", root)? {
                let entry = entry.at("read job log directory entry", root)?;
                let name = entry.file_name();
                let Some(id) = name.to_str().filter(|id| valid_id(id).is_ok()) else {
                    continue;
                };
                if entry.file_type()?.is_dir() {
                    discard(id)?;
                }
            }
        }
        Ok(())
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn generation(file: &fs::Metadata) -> Generation {
    (file.dev(), file.ino())
}

// Compare around the whole API read, including both streams. Holding the open file keeps
// its inode from being reused while checking the path. On rotation, discard the mixed batch
// and try once more; a subsequent poll can read the stable generation if this one cannot.
pub(crate) fn read_stable<T>(
    path: &Path,
    mut read: impl FnMut(Option<Generation>) -> T,
) -> io::Result<Option<(bool, T)>> {
    for retried in [false, true] {
        let file = optional(fs::File::open(path))?;
        let before = file.as_ref().map(fs::File::metadata).transpose()?;
        let before = before.as_ref().map(generation);
        let captured = read(before);
        if before == optional(fs::metadata(path))?.as_ref().map(generation) {
            return Ok(Some((retried, captured)));
        }
    }
    Ok(None)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => Ok(result.at("remove job log directory", path)?),
    }
}

fn set_logging(doc: &mut Value, id: &str, host: Option<&str>) -> Result<()> {
    if let Some(Value::Mapping(services)) = doc.get_mut("services") {
        for (name, service) in services {
            let driver = if host.is_some() {
                "k8s-file"
            } else {
                "json-file"
            };
            let mut logging = Mapping::from_iter([("driver".into(), driver.into())]);
            if let Some(host) = host {
                let name = crate::scratch_dirs::component(name.as_str().unwrap_or_default())?;
                let path = format!("{host}/{id}-{name}.log").replace('$', "$$");
                logging.insert(
                    "options".into(),
                    Mapping::from_iter([
                        ("path".into(), path.into()),
                        ("max-size".into(), MAX_SIZE.to_string().into()),
                    ])
                    .into(),
                );
            }
            service["logging"] = Value::Tagged(Box::new(TaggedValue {
                tag: Tag::new("!override"),
                value: logging.into(),
            }));
        }
    }
    Ok(())
}

/// Classify a rejection without exposing Compose output, which can contain secrets.
pub(crate) fn log_option_refused(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).lines().any(|line| {
        let line = line.to_ascii_lowercase();
        let Some(daemon) = line
            .split_once("error response from daemon:")
            .map(|(_, text)| text)
        else {
            return false;
        };
        daemon.contains("invalid log driver")
            || (daemon.contains("no log driver named") && daemon.contains("k8s-file"))
            || (["log option", "log opt", "logging option", "logging driver"]
                .iter()
                .any(|word| daemon.contains(word))
                && [
                    "unsupported",
                    "unknown",
                    "invalid",
                    "not supported",
                    "not allowed",
                ]
                .iter()
                .any(|word| daemon.contains(word)))
    })
}

impl Runner {
    /// A successful create returns whether it took a single engine call.
    pub(crate) fn compose_create(
        &self,
        attempt: &Attempt,
        action: &[&str],
        logging: Logging,
    ) -> Result<bool> {
        match self.compose(attempt, action) {
            Err(Error::LogOptionRefused) if logging == Logging::Tmpfs => {}
            result => return result.map(|()| true),
        }
        // Simultaneous starts may each have written a tmpfs override before the first refusal.
        if !self.job_logs.refused.swap(true, Ordering::Relaxed) {
            eprintln!(
                "wrq: engine refused k8s-file job logging; falling back to json-file until restart"
            );
        }
        // Compose may already have created some services. Remove only this attempt's owned
        // containers so the retry cannot reuse one with the rejected logging configuration.
        for id in self.resources(&attempt.id)? {
            docker::Local.remove("container", &id)?;
        }
        self.job_logs.release(&attempt.id)?;
        let path = self.directory(&attempt.id).join("override.yml");
        let mut doc = serde_norway::from_slice(&fs::read(&path)?)?;
        set_logging(&mut doc, &attempt.id, None)?;
        fs::write(path, serde_norway::to_string(&doc)?)?;
        self.compose(attempt, action).map(|()| false)
    }
}
