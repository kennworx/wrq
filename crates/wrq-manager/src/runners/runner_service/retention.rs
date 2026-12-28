//! Protects accepted attempts and retires unreferenced runner inputs.
//! Reconciles reference snapshots before pruning archives and checkpoints.

use super::{fs, Outcome, Path, PathBuf, Phase, Result, Runner};

pub(crate) fn save_checkpoint_references(
    root: &Path,
    references: &std::collections::BTreeSet<String>,
) -> Result<()> {
    fs::create_dir_all(root.join("attempts"))?;
    let path = root.join("attempts/checkpoint-references.json");
    let staging = root.join("attempts/checkpoint-references.new");
    fs::write(&staging, serde_json::to_vec(references)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

pub(crate) fn protect_attempt(root: &Path, id: &str) -> Result<()> {
    let path = root.join("attempts/accepted-attempts.json");
    let mut accepted: std::collections::BTreeSet<String> = if path.is_file() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        std::collections::BTreeSet::new()
    };
    accepted.insert(id.into());
    save_reference_set(root, "accepted-attempts", &accepted)?;
    wrq_runner::number_start(&root.join("attempts"), id)?;
    Ok(())
}

pub(crate) fn retire_attempts(
    root: &Path,
    retired: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let path = root.join("attempts/accepted-attempts.json");
    if path.is_file() {
        let mut accepted: std::collections::BTreeSet<String> =
            serde_json::from_slice(&fs::read(path)?)?;
        accepted.retain(|id| !retired.contains(id));
        save_reference_set(root, "accepted-attempts", &accepted)?;
    }
    Ok(())
}

pub(super) fn save_reference_set(
    root: &Path,
    name: &str,
    references: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let path = root.join(format!("attempts/{name}.json"));
    let staging = root.join(format!("attempts/{name}.new"));
    fs::write(&staging, serde_json::to_vec(references)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

pub(crate) fn retain_archives(root: &Path, runner: &Runner) -> Result<()> {
    let removed = retain_with_inputs(root, runner, std::collections::BTreeSet::new())?;
    if let Some(line) = crate::archive::report_sweep(None, removed) {
        eprintln!("{line}");
    }
    Ok(())
}

pub(super) fn retain_with_inputs(
    root: &Path,
    runner: &Runner,
    mut needed: std::collections::BTreeSet<PathBuf>,
) -> Result<crate::archive::Removed> {
    let mut checkpoints = std::collections::BTreeSet::new();
    let reference_path = root.join("attempts/checkpoint-references.json");
    let references: Option<std::collections::BTreeSet<String>> = if reference_path.is_file() {
        Some(serde_json::from_slice(&fs::read(reference_path)?)?)
    } else {
        None
    };
    let accepted_path = root.join("attempts/accepted-attempts.json");
    let mut accepted: std::collections::BTreeSet<String> = if accepted_path.is_file() {
        serde_json::from_slice(&fs::read(&accepted_path)?)?
    } else {
        std::collections::BTreeSet::new()
    };
    accepted.retain(|id| !finished_without_checkpoint(runner, id));
    save_reference_set(root, "accepted-attempts", &accepted)?;
    for entry in fs::read_dir(root.join("attempts"))? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if runner.has_attempt(&id).unwrap_or(false) {
            let attempt = runner.attempt(&id)?;
            if !matches!(attempt.phase, Phase::Ended | Phase::Paused) {
                checkpoints.insert(attempt.id.clone());
            }
            // Once the coordinator names references, an ended attempt's checkpoint stays only
            // when it names it or the attempt is accepted and not yet retired: the job ended
            // otherwise, and nobody can resume it.
            let kept = attempt.checkpoint.filter(|checkpoint| {
                attempt.phase != Phase::Ended
                    || accepted.contains(&attempt.id)
                    || references
                        .as_ref()
                        .is_none_or(|references| references.contains(&checkpoint.attempt))
            });
            // Like the coordinator, a runner keeps an input only while its attempt has not ended;
            // a paused one, whose checkpoint is kept, resumes from it.
            if attempt.phase != Phase::Ended
                || (matches!(attempt.outcome, Some(Outcome::Paused(_))) && kept.is_some())
            {
                needed.insert(attempt.tree.with_extension("tar.gz"));
                needed.insert(attempt.tree.clone());
            }
            if let Some(checkpoint) = kept {
                checkpoints.insert(checkpoint.attempt);
            }
        }
    }
    let expired = root.join("attempts/expired");
    if expired.is_dir() {
        for entry in fs::read_dir(expired)? {
            let entry = entry?;
            if entry.path().extension() == Some(std::ffi::OsStr::new("new")) {
                continue;
            }
            let attempt = runner.recover_attempt(&entry.file_name().to_string_lossy())?;
            if keeps_expired_input(&attempt, references.as_ref(), &accepted) {
                needed.insert(attempt.tree.with_extension("tar.gz"));
                needed.insert(attempt.tree);
                checkpoints.insert(attempt.id.clone());
                if let Some(checkpoint) = attempt.checkpoint {
                    checkpoints.insert(checkpoint.attempt);
                }
            }
        }
    }
    // A snapshot the coordinator still names is kept even when no record here says so: a sweep
    // between a checkpoint's creation and its record must not remove what a job will resume from.
    checkpoints.extend(references.into_iter().flatten());
    let removed = crate::archive::prune_archives(
        root,
        &needed,
        std::time::SystemTime::now(),
        runner.config().archive_retention_age,
    )?;
    crate::archive::prune_checkpoints(root, |name| {
        checkpoints.contains(&name.to_string_lossy().into_owned())
    })?;
    Ok(removed)
}

fn keeps_expired_input(
    attempt: &wrq_runner::Attempt,
    references: Option<&std::collections::BTreeSet<String>>,
    accepted: &std::collections::BTreeSet<String>,
) -> bool {
    accepted.contains(&attempt.id)
        || references.map_or_else(
            || attempt.checkpoint.is_some(),
            |references| references.contains(&attempt.id),
        )
}

fn finished_without_checkpoint(runner: &Runner, id: &str) -> bool {
    runner
        .recover_attempt(id)
        .is_ok_and(|attempt| attempt.phase == Phase::Ended && attempt.checkpoint.is_none())
}
