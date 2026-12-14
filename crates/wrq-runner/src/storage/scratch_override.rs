//! Pure construction of disposable volume overrides; the caller owns directory lifecycle.

use std::path::{Path, PathBuf};

use serde_norway::{Mapping, Value};

/// Add bind-backed local drivers for the volumes selected by `disposable`.
///
/// The caller supplies validated path components and must create the returned directories
/// before using the override and clean them up after the attempt.
pub fn scratch_override(
    volumes: &Mapping,
    scratch_dir: &Path,
    project: &str,
    run: &str,
    disposable: impl Fn(&str, &Value) -> bool,
) -> (Mapping, Vec<PathBuf>) {
    let mut result = volumes.clone();
    let mut dirs = Vec::new();
    for (name, volume) in &mut result {
        let Some(name) = name.as_str() else { continue };
        if volume
            .get("external")
            .is_some_and(|external| external.as_bool() != Some(false))
            || !disposable(name, volume)
        {
            continue;
        }
        let path = scratch_dir.join(project).join(run).join(name);
        let mut options = Mapping::new();
        options.insert("type".into(), "none".into());
        options.insert("o".into(), "bind".into());
        options.insert("device".into(), path.to_string_lossy().into_owned().into());
        let mut mapping = volume.as_mapping().cloned().unwrap_or_default();
        mapping.insert("driver".into(), "local".into());
        mapping.insert("driver_opts".into(), options.into());
        *volume = mapping.into();
        dirs.push(path);
    }
    (result, dirs)
}
