//! Instance-scoped disposable directories at `<scratch_dir>/<instance-id>/<project>/<run>/<name>`.
//! Preparation and release are serialized against the runner's own orphan sweep.

use crate::{
    identity_locks::{lock, IdentityLocks},
    runner::IoContext,
};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

type Run = (String, String);

pub(crate) fn startup(root: &Path, instance: &str) -> Result<ScratchDirs, String> {
    let display = root.display();
    let metadata = fs::metadata(root).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            format!("scratch_dir {display} does not exist")
        } else {
            format!("cannot inspect scratch_dir {display}: {error}")
        }
    })?;
    if !metadata.is_dir() {
        return Err(format!("scratch_dir {display} is not a directory"));
    }
    tempfile::Builder::new()
        .prefix(".wrq-write-check-")
        .tempfile_in(root)
        .map_err(|error| format!("scratch_dir {display} is not writable: {error}"))?;
    let instance_path = root.join(instance);
    let existed = instance_path.exists();
    let scratch = ScratchDirs::new(root, instance).map_err(|error| {
        format!(
            "cannot open scratch directory {}: {error}",
            instance_path.display()
        )
    })?;
    if !existed {
        eprintln!("wrq: created scratch directory {}", instance_path.display());
    }
    check_instance(&instance_path)?;
    Ok(scratch)
}

pub(crate) fn check_instance(path: &Path) -> Result<(), String> {
    fs::read_dir(path).map_err(|error| {
        format!(
            "scratch directory {} is not readable: {error}",
            path.display()
        )
    })?;
    tempfile::Builder::new()
        .prefix(".wrq-write-check-")
        .tempfile_in(path)
        .map_err(|error| {
            format!(
                "scratch directory {} is not writable: {error}",
                path.display()
            )
        })?;
    Ok(())
}

/// Owns one runner instance's scratch subtree. Keep one value for the runner's lifetime.
///
/// The caller passes recovered live attempts to each sweep. Preparations made since startup are
/// tracked under the same lock as sweeping, even before their attempt records are published.
pub struct ScratchDirs {
    root: PathBuf,
    active: Mutex<BTreeSet<Run>>,
    projects: IdentityLocks,
}

/// Validate a single literal directory component without normalizing aliases.
pub(crate) fn component(value: &str) -> io::Result<&str> {
    let mut parts = Path::new(value).components();
    if matches!(parts.next(), Some(Component::Normal(name)) if name == std::ffi::OsStr::new(value))
        && parts.next().is_none()
    {
        Ok(value)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scratch path component is invalid",
        ))
    }
}

pub(crate) fn directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "scratch component is not a directory",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(path),
        Err(error) => Err(error),
    }
}

pub(super) fn remove_empty(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

impl ScratchDirs {
    /// Open a runner's instance subtree under an existing scratch root.
    pub fn new(root: &Path, instance: &str) -> io::Result<Self> {
        if !root.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "scratch root must be absolute",
            ));
        }
        let path = root.join(component(instance)?);
        directory(&path)?;
        Ok(Self {
            root: path,
            active: Mutex::new(BTreeSet::new()),
            projects: IdentityLocks::default(),
        })
    }

    /// Create and protect a volume directory before a container can start.
    pub fn prepare(&self, project: &str, run: &str, name: &str) -> io::Result<PathBuf> {
        let (project, run, name) = (component(project)?, component(run)?, component(name)?);
        let project_lock = self.projects.get(project)?;
        let _project = lock(&project_lock)?;
        let project_path = self.root.join(project);
        let run_path = project_path.join(run);
        directory(&project_path)?;
        directory(&run_path)?;
        directory(&run_path.join(name))?;
        lock(&self.active)?.insert((project.into(), run.into()));
        Ok(run_path.join(name))
    }

    /// Remove an ended run's directories, including after cancellation.
    pub fn release(&self, project: &str, run: &str) -> io::Result<()> {
        let (project, run) = (component(project)?, component(run)?);
        let project_lock = self.projects.get(project)?;
        let _project = lock(&project_lock)?;
        let project_path = self.root.join(project);
        // Do not follow a replaced project symlink.
        if project_path.exists() {
            directory(&project_path)?;
            match fs::remove_dir_all(project_path.join(run)) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            remove_empty(&project_path)?;
        }
        lock(&self.active)?.remove(&(project.into(), run.into()));
        Ok(())
    }

    /// Remove runs not in the recovered live set or this process's protected set.
    pub fn sweep(&self, live: &BTreeSet<Run>) -> io::Result<()> {
        for project in fs::read_dir(&self.root).at("list scratch directory", &self.root)? {
            let project = project.at("read scratch directory entry", &self.root)?;
            if !project
                .file_type()
                .at("inspect scratch project", &project.path())?
                .is_dir()
            {
                continue;
            }
            let Some(project_name) = project.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let project_lock = self.projects.get(&project_name)?;
            let _project = lock(&project_lock)?;
            let runs = match fs::read_dir(project.path()) {
                Ok(runs) => runs,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).at("list scratch project", &project.path()),
            };
            for run in runs {
                let run = run.at("read scratch project entry", &project.path())?;
                if !run
                    .file_type()
                    .at("inspect scratch attempt", &run.path())?
                    .is_dir()
                {
                    continue;
                }
                let Some(run_name) = run.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let key = (project_name.clone(), run_name);
                let protected = live.contains(&key) || lock(&self.active)?.contains(&key);
                if !protected {
                    fs::remove_dir_all(run.path()).at("remove scratch attempt", &run.path())?;
                }
            }
            remove_empty(&project.path()).at("remove empty scratch project", &project.path())?;
        }
        Ok(())
    }
}
