//! Conservative retention of version build directories, separate from image records.
use anyhow::Context;
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const MISSING_LAUNCHER: &str = "versions: build prune skipped (the launcher does not report its selected version); restart with an updated launcher image";
static MISSING_LAUNCHER_REPORTED: AtomicBool = AtomicBool::new(false);

use wrq_core::is_runner_version as version;

fn build(path: &Path, name: &str) -> bool {
    if !version(name) || !path.join("wrq").is_file() {
        return false;
    }
    fs::read_to_string(path.join("manifest.toml"))
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|manifest| manifest.get("version")?.as_str().map(str::to_owned))
        .is_some_and(|declared| declared == name)
}

/// Report a missing launcher identity once, including when the daily pass is not yet due.
pub(crate) fn launcher() -> Option<String> {
    let launcher = std::env::var(crate::version_inventory::LAUNCHER_VERSION).ok();
    if launcher.as_deref().is_none_or(|name| !version(name)) {
        if !MISSING_LAUNCHER_REPORTED.swap(true, Ordering::Relaxed) {
            eprintln!("{MISSING_LAUNCHER}");
        }
        return None;
    }
    launcher
}

/// Run after an image-retention decision, using the same daily schedule.
pub(crate) fn run(root: &Path, running: &str, keep: usize) {
    let Some(launcher) = launcher() else {
        return;
    };
    prune_with(
        root,
        running,
        Some(&launcher),
        keep,
        &mut io::stderr(),
        |path| fs::remove_dir_all(path),
    );
}

pub(crate) fn predecessor(root: &Path, running: &str) -> anyhow::Result<Option<String>> {
    let path = root.join("state.sqlite");
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(crate::SqliteStore::open_version_build(&path)?
        .runner_version(running)?
        .and_then(|record| record.replaces))
}

pub(crate) fn prune_with(
    root: &Path,
    running: &str,
    launcher: Option<&str>,
    keep: usize,
    log: &mut impl Write,
    remove: impl Fn(&Path) -> io::Result<()>,
) {
    let Some(launcher) = launcher.filter(|name| version(name)) else {
        let _written = writeln!(log, "{MISSING_LAUNCHER}");
        return;
    };
    let protection = (|| {
        Ok::<_, anyhow::Error>((
            predecessor(root, running)?,
            crate::update_apply::OpenApply::protected(root)?,
            crate::fallback_pins::read(root).context("cannot read launcher pins")?,
        ))
    })();
    let (previous, open, pins) = match protection {
        Ok(protection) => protection,
        Err(error) => {
            let _written = writeln!(log, "versions: cannot read build protection: {error:#}");
            return;
        }
    };
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            let _written = writeln!(log, "versions: cannot list builds: {error}");
            return;
        }
    };
    let mut builds = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            let _written = writeln!(log, "versions: cannot inspect entry");
            return;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type();
        let is_dir = kind.as_ref().is_ok_and(fs::FileType::is_dir);
        if is_dir && crate::version_history::is_staged(&entry.path()) {
            continue;
        }
        if is_dir && build(&entry.path(), &name) {
            builds.push(name);
        } else if !(kind.as_ref().is_ok_and(fs::FileType::is_file)
            && (name.strip_suffix(".json").is_some_and(version)
                || name == "image-prune-schedule"
                || name == "image-prune-schedule.new"))
        {
            let _written = writeln!(log, "versions: kept {name} (unrecognized)");
        }
    }
    builds.sort_by_key(|name| (crate::switch::order(name), name.clone()));
    let remove_count = builds.len().saturating_sub(keep);
    for name in builds.iter().take(remove_count) {
        let directory = root.join("versions").join(name);
        if name == running
            || name == launcher
            || pins.contains(name)
            || previous.as_ref() == Some(name)
            || open.as_ref().is_some_and(|apply| apply.protects(name))
            || directory.join(crate::switch::FAILED).exists()
            || directory.join("bad").exists()
        {
            continue;
        }
        match remove(&directory) {
            Ok(()) => {
                let _written = writeln!(
                    log,
                    "wrq: removed version {name} (older than the newest {keep})"
                );
            }
            Err(error) => {
                let _written = writeln!(log, "versions: could not remove {name}: {error}");
            }
        }
    }
}
