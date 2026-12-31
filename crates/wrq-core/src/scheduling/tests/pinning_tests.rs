use crate::host_config::CpuId;
use crate::pinning::{pick_cpus, pick_dedicated};

#[test]
fn a_run_long_enough_is_taken_from_its_start() {
    assert_eq!(pick_cpus(&[0, 1, 2, 3, 4, 5], 4), [0, 1, 2, 3]);
}

// r[verify sched.pinning]
#[test]
fn the_shortest_run_that_fits_is_preferred_so_longer_ones_stay_whole() {
    // Runs: 0-5 (6 long), 8-11 (4 long). A job of 4 takes the 4-long run.
    assert_eq!(
        pick_cpus(&[0, 1, 2, 3, 4, 5, 8, 9, 10, 11], 4),
        [8, 9, 10, 11]
    );
}

#[test]
fn a_tie_between_equal_runs_goes_to_the_lower_ids() {
    assert_eq!(pick_cpus(&[0, 1, 4, 5], 2), [0, 1]);
}

#[test]
fn without_a_long_enough_run_the_longest_runs_are_taken_whole() {
    // Runs: 0-2, 5-6, 9. Five ids need all of 0-2 and 5-6.
    assert_eq!(pick_cpus(&[0, 1, 2, 5, 6, 9], 5), [0, 1, 2, 5, 6]);
    // Four ids: the 3-run, then one id from the next-longest run.
    assert_eq!(pick_cpus(&[0, 1, 2, 5, 6, 9], 4), [0, 1, 2, 5]);
}

#[test]
fn scattered_ids_come_back_ascending() {
    assert_eq!(pick_cpus(&[3, 5, 7], 2), [3, 5]);
    assert_eq!(pick_cpus(&[3, 5, 7], 3), [3, 5, 7]);
}

#[test]
fn asking_for_more_than_is_free_returns_what_there_is() {
    assert_eq!(pick_cpus(&[1, 2], 5), [1, 2]);
    assert!(pick_cpus(&[], 1).is_empty());
}

#[test]
fn the_largest_id_does_not_overflow_the_run_check() {
    assert_eq!(
        pick_cpus(&[u32::MAX - 1, u32::MAX], 2),
        [u32::MAX - 1, u32::MAX]
    );
}

#[test]
fn a_dedicated_pick_takes_a_run_that_holds_the_job_as_pick_cpus_does() {
    let free = [0, 1, 2, 3, 4, 5, 8, 9, 10, 11];
    assert_eq!(pick_dedicated(&free, 4), pick_cpus(&free, 4));
    assert_eq!(pick_dedicated(&[0, 1, 4, 5], 2), [0, 1]);
}

// r[verify sched.pinning]
#[test]
fn the_remainder_after_the_largest_runs_goes_to_the_run_that_fits_it_best() {
    // Runs: 0-2, 5-6, 9. Four ids: the 3-run, then the lone id 9 rather than half of 5-6.
    assert_eq!(pick_dedicated(&[0, 1, 2, 5, 6, 9], 4), [0, 1, 2, 9]);
    // Runs: 0-5, 8-9, 12-14, 20. Eight ids: no run holds them; the 6-run, then the 2-run.
    assert_eq!(
        pick_dedicated(&[0, 1, 2, 3, 4, 5, 8, 9, 12, 13, 14, 20], 8),
        [0, 1, 2, 3, 4, 5, 8, 9]
    );
}

#[test]
fn no_more_runs_are_taken_than_needed() {
    // Runs of 3, 3, 1, 1, 1, 1: five ids are two runs (3 + 2 of the other 3-run), not five.
    let free = [0, 1, 2, 5, 6, 7, 10, 12, 14, 16];
    assert_eq!(pick_dedicated(&free, 5), [0, 1, 2, 5, 6]);
}

#[test]
fn a_dedicated_pick_returns_what_there_is_when_asked_for_more() {
    assert_eq!(pick_dedicated(&[1, 2], 5), [1, 2]);
    assert!(pick_dedicated(&[], 1).is_empty());
    assert_eq!(pick_dedicated(&[3, 5, 7], 2), [3, 5]);
}

/// The old rule: the free ids in id order, one by one.
fn first_fit(free: &[CpuId], need: usize) -> Vec<CpuId> {
    free.iter().copied().take(need).collect()
}

/// A tiny deterministic generator, so a failure repeats.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % n as u64).unwrap()
    }
}

/// How many jobs a random start/end sequence admits on the TLA set (ids 4-15), and how many of
/// them end up in more than one run of ids. Jobs ask for 2, 4, 4 or 8 CPUs.
fn split_jobs(seed: u64, pick: fn(&[CpuId], usize) -> Vec<CpuId>) -> (usize, usize) {
    let mut rng = Rng(seed);
    let mut running: Vec<Vec<CpuId>> = Vec::new();
    let (mut all, mut split) = (0, 0);
    for _ in 0..60 {
        if rng.below(2) == 0 && !running.is_empty() {
            running.swap_remove(rng.below(running.len()));
            continue;
        }
        let need = [2, 4, 4, 8][rng.below(4)];
        let free: Vec<CpuId> = (4..16)
            .filter(|cpu| !running.iter().any(|job| job.contains(cpu)))
            .collect();
        if free.len() < need {
            continue;
        }
        let cpus = pick(&free, need);
        assert_eq!(cpus.len(), need);
        if cpus.windows(2).any(|pair| pair[1] != pair[0] + 1) {
            split += 1;
        }
        all += 1;
        running.push(cpus);
    }
    (all, split)
}

#[test]
fn dedicated_picks_split_far_fewer_jobs_than_first_fit() {
    let (mut old, mut new, mut admitted) = (0, 0, 0);
    for seed in 1..=1000 {
        old += split_jobs(seed, first_fit).1;
        let (all, split) = split_jobs(seed, pick_dedicated);
        (new, admitted) = (new + split, admitted + all);
    }
    // Measured on these 1,000 sequences: first fit splits 1,121 of 26,087 admitted jobs, the
    // dedicated pick 610 (many splits are forced: no run of the size is free). The bounds leave
    // room: at most 70% of first fit's splits and at most 5% of the jobs.
    assert!(
        new * 10 <= old * 7 && new * 20 <= admitted,
        "split jobs of {admitted}: first fit {old}, dedicated {new}"
    );
}
