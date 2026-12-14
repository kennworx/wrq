//! Choosing which CPU ids a job gets from the ones that are free: contiguous ids preferred, so
//! sibling threads, which are adjacent ids on some hosts, tend to stay together.

use std::cmp::Reverse;

use crate::host_config::CpuId;

/// Pick `count` ids from `free` (ascending). One contiguous run is taken when any run is long
/// enough, the shortest such run so the longer ones stay whole; otherwise the longest runs are
/// taken whole until `count` ids are found. Fewer come back only when `free` holds fewer.
pub(crate) fn pick_cpus(free: &[CpuId], count: usize) -> Vec<CpuId> {
    let mut runs = runs(free);
    if let Some(run) = runs
        .iter()
        .filter(|run| run.len() >= count)
        .min_by_key(|run| (run.len(), run.first().copied()))
    {
        return run.iter().copied().take(count).collect();
    }
    runs.sort_by_key(|run| (Reverse(run.len()), run.first().copied()));
    let mut picked: Vec<CpuId> = runs.into_iter().flatten().take(count).collect();
    picked.sort_unstable();
    picked
}

/// Pick `count` ids from `free` (ascending) for a job on dedicated cores (a TLA or Quint job): as
/// [`pick_cpus`] while one run holds the job. Otherwise the largest runs are taken whole until what
/// is left fits one of the runs not taken, which holds it best fit, so no more runs are used than
/// needed.
pub(crate) fn pick_dedicated(free: &[CpuId], count: usize) -> Vec<CpuId> {
    let mut runs = runs(free);
    runs.sort_by_key(|run| (Reverse(run.len()), run.first().copied()));
    let mut picked = Vec::with_capacity(count);
    while picked.len() < count {
        let left = count - picked.len();
        let fit = runs
            .iter()
            .filter(|run| run.len() >= left)
            .min_by_key(|run| (run.len(), run.first().copied()));
        if let Some(run) = fit {
            picked.extend(run.iter().take(left));
        } else if runs.is_empty() {
            break;
        } else {
            picked.extend(runs.remove(0));
        }
    }
    picked.sort_unstable();
    picked
}

/// Split ascending ids into runs of consecutive ids.
fn runs(free: &[CpuId]) -> Vec<Vec<CpuId>> {
    let mut runs: Vec<Vec<CpuId>> = Vec::new();
    for &id in free {
        match runs.last_mut() {
            Some(run) if run.last().and_then(|last| last.checked_add(1)) == Some(id) => {
                run.push(id);
            }
            _ => runs.push(vec![id]),
        }
    }
    runs
}
