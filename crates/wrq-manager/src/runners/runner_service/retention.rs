//! Protects accepted attempts and retires unreferenced runner inputs.
//! Reconciles reference snapshots before pruning archives and checkpoints.

use super::{Outcome, Path, PathBuf, Phase, Result, Runner};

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
    let store = runner.retention_store()?;
    let state = store.retention_state()?;
    let references = state.checkpoint_refs;
    let mut accepted = std::collections::BTreeSet::new();
    let mut finished = Vec::new();
    for id in state.accepted.into_keys() {
        if finished_without_checkpoint(runner, &id) {
            finished.push(id);
        } else {
            accepted.insert(id);
        }
    }
    if !finished.is_empty() {
        store.release_starts(&finished)?;
    }
    for id in runner.archive_ids()? {
        let attempt = runner.attempt_facts(&id)?;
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
    wrq_runner::expired::visit(
        &root.join("attempts"),
        |id, checkpoint| {
            accepted.contains(id)
                || references
                    .as_ref()
                    .map_or(checkpoint, |refs| refs.contains(id))
        },
        |attempt| {
            needed.insert(attempt.tree.with_extension("tar.gz"));
            needed.insert(attempt.tree);
            checkpoints.insert(attempt.id);
            if let Some(checkpoint) = attempt.checkpoint {
                checkpoints.insert(checkpoint.attempt);
            }
        },
    )?;
    // A snapshot the coordinator still names is kept even when no record here says so: a sweep
    // between a checkpoint's creation and its record must not remove what a job will resume from.
    checkpoints.extend(references.into_iter().flatten());
    let sweep = crate::archive::prune_archives(
        root,
        &needed,
        std::time::SystemTime::now(),
        runner.config().archive_retention_age,
    )?;
    crate::archive::prune_checkpoints(root, |name| {
        checkpoints.contains(&name.to_string_lossy().into_owned())
    })?;
    Ok(sweep.removed)
}

fn finished_without_checkpoint(runner: &Runner, id: &str) -> bool {
    runner
        .recover_facts(id)
        .is_ok_and(|attempt| attempt.phase == Phase::Ended && attempt.checkpoint.is_none())
}
