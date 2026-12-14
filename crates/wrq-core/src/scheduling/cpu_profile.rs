//! Pure CPU usage profile admission check.

/// CPU demand for one pool job, in thousandths of a CPU.
#[derive(Debug, Clone, Copy)]
pub struct ProfileDemand<'a> {
    /// Ten-second buckets, or no usable history.
    pub profile: Option<&'a [Option<u64>]>,
    /// Declared CPU quota in thousandths.
    pub declared: u64,
    /// Elapsed seconds since the job started; zero for a newcomer.
    pub elapsed_secs: u64,
    /// Live peak in thousandths; considered only at the first step.
    pub live: u64,
}

impl ProfileDemand<'_> {
    pub(crate) fn at(self, step_secs: u64) -> u64 {
        let Some(profile) = self.profile.filter(|profile| !profile.is_empty()) else {
            return self.declared;
        };
        let index = usize::try_from(self.elapsed_secs.saturating_add(step_secs) / 10)
            .unwrap_or(usize::MAX)
            .min(profile.len() - 1);
        profile[index].unwrap_or(self.declared)
    }
}

/// Ramp duration: two consecutive buckets at or below the full profile's later-half
/// median must complete after the last above-median startup bucket, or from the first
/// median bucket if none exceeds it before the cap.
#[expect(
    clippy::indexing_slicing,
    reason = "half length and nonempty median indices are in bounds"
)]
pub(crate) fn ramp_secs(profile: &[Option<u64>], cap: u32) -> u32 {
    let mut later: Vec<_> = profile[profile.len() / 2..]
        .iter()
        .flatten()
        .copied()
        .collect();
    if later.is_empty() {
        return cap;
    }
    later.sort_unstable();
    // For integer buckets, comparing to the rounded-down median suffices.
    let level = u64::midpoint(later[(later.len() - 1) / 2], later[later.len() / 2]);
    let mut startup = profile.iter().take(cap.div_ceil(10) as usize);
    // A setup blip can precede the compile peak; a steady compile may only reach the median.
    let start = startup
        .clone()
        .rposition(|cpu| cpu.is_some_and(|v| v > level))
        .map(|i| i + 1)
        .or_else(|| startup.position(|cpu| *cpu == Some(level)))
        .unwrap_or(0);
    profile
        .windows(2)
        .take(
            usize::try_from(cap / 10)
                .unwrap_or(usize::MAX)
                .saturating_sub(1),
        )
        .enumerate()
        .skip(start)
        .find(|(_, pair)| pair.iter().all(|cpu| cpu.is_some_and(|v| v <= level)))
        .map_or(cap, |(index, _)| {
            (u32::try_from(index).unwrap_or_default() + 2) * 10
        })
}

/// Whether the newcomer and running jobs fit at each ten-second step through the horizon.
#[must_use]
pub fn profile_fits(
    running: &[ProfileDemand<'_>],
    newcomer: &ProfileDemand<'_>,
    horizon_secs: u32,
    pool_milli_cpus: u64,
) -> bool {
    (0..=u64::from(horizon_secs) / 10).all(|step| {
        let secs = step * 10;
        let used = running.iter().fold(newcomer.at(secs), |sum, job| {
            let demand = job.at(secs);
            sum.saturating_add(if step == 0 {
                demand.max(job.live)
            } else {
                demand
            })
        });
        used <= pool_milli_cpus
    })
}
