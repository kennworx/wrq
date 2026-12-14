//! Pure TLA configuration selection.

use std::path::{Component, Path, PathBuf};
use wrq_core::{JobFile, JobFileError, TlaCfg};

#[derive(Debug)]
pub(crate) enum SelectError {
    Unknown {
        job: String,
        requested: String,
        declared: Vec<String>,
    },
    Ambiguous {
        job: String,
        requested: String,
        declared: Vec<String>,
    },
    NotTla,
    Job(JobFileError),
}

impl std::fmt::Display for SelectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown {
                job,
                requested,
                declared,
            } => write!(
                f,
                "error: job '{job}' has no configuration '{requested}'; it declares: {}",
                declared.join(", ")
            ),
            Self::Ambiguous { job, requested, declared } => write!(
                f,
                "error: job '{job}' configuration path '{requested}' is ambiguous; use a declared name: {}",
                declared.join(", ")
            ),
            Self::NotTla => write!(f, "--config requires a TLA job"),
            Self::Job(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SelectError {}

// Lexically normalise without touching the filesystem; do not let `..` escape the root.
fn normalise(path: &Path) -> Option<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                result.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(result.components().next_back(), Some(Component::Normal(_))) {
                    return None;
                }
                result.pop();
            }
        }
    }
    Some(result)
}

pub(crate) fn select_configurations(
    job_file: &JobFile,
    job_name: &str,
    requested: &[String],
    job_file_dir: &Path,
    worktree: &Path,
) -> Result<Vec<TlaCfg>, SelectError> {
    let job = job_file
        .tla(job_name)
        .map_err(SelectError::Job)?
        .ok_or(SelectError::NotTla)?;
    if requested.is_empty() {
        return Ok(job.cfgs.clone());
    }
    let root = normalise(worktree);
    let mut selected = Vec::new();
    for request in requested {
        let path = Path::new(request);
        let resolved = root.as_ref().and_then(|root| {
            normalise(&if path.is_absolute() {
                path.to_path_buf()
            } else {
                root.join(path)
            })
            .and_then(|path| path.strip_prefix(root).ok().map(Path::to_path_buf))
        });
        // A declared name takes precedence over a different configuration's path.
        let found = if let Some(cfg) = job.cfgs.iter().find(|cfg| cfg.name() == request) {
            Some(cfg)
        } else {
            let matches: Vec<_> = job
                .cfgs
                .iter()
                .filter(|cfg| {
                    let declared = normalise(&job_file_dir.join(&job.model_dir).join(cfg.name()));
                    resolved
                        .as_ref()
                        .zip(declared.as_ref())
                        .zip(root.as_ref())
                        .is_some_and(|((requested, declared), root)| {
                            declared
                                .strip_prefix(root)
                                .is_ok_and(|path| path == requested)
                        })
                })
                .collect();
            if matches.len() > 1 {
                return Err(SelectError::Ambiguous {
                    job: job_name.into(),
                    requested: request.clone(),
                    declared: matches.iter().map(|cfg| cfg.name().to_owned()).collect(),
                });
            }
            matches.first().copied()
        };
        let cfg = found.ok_or_else(|| SelectError::Unknown {
            job: job_name.into(),
            requested: request.clone(),
            declared: job.cfgs.iter().map(|cfg| cfg.name().to_owned()).collect(),
        })?;
        if !selected.contains(cfg) {
            selected.push(cfg.clone());
        }
    }
    Ok(selected)
}
