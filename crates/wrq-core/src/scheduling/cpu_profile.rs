//! Pure CPU usage profile admission check.
//! Evaluates demand at ten-second bucket boundaries.

use std::time::Duration;

const PROFILE_BUCKET: Duration = Duration::from_secs(10);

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

impl<'a> ProfileDemand<'a> {
    fn timed(self) -> TimedProfileDemand<'a> {
        TimedProfileDemand {
            profile: self.profile,
            declared: self.declared,
            elapsed: Duration::from_secs(self.elapsed_secs),
            live: self.live,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TimedProfileDemand<'a> {
    pub(crate) profile: Option<&'a [Option<u64>]>,
    pub(crate) declared: u64,
    pub(crate) elapsed: Duration,
    pub(crate) live: u64,
}

impl TimedProfileDemand<'_> {
    fn at(self, step: Duration) -> u64 {
        let Some(profile) = self.profile.filter(|profile| !profile.is_empty()) else {
            return self.declared;
        };
        let index = usize::try_from(whole_buckets(self.elapsed.saturating_add(step)))
            .unwrap_or(usize::MAX)
            .min(profile.len() - 1);
        profile[index].unwrap_or(self.declared)
    }
}

fn whole_buckets(span: Duration) -> u64 {
    span.as_secs() / PROFILE_BUCKET.as_secs()
}

fn bucket_boundary(index: u64) -> Duration {
    Duration::from_secs(index.saturating_mul(PROFILE_BUCKET.as_secs()))
}

/// Ramp duration: two consecutive buckets at or below the full profile's later-half
/// median must complete after the last above-median startup bucket, or from the first
/// median bucket if none exceeds it before the cap.
#[expect(
    clippy::indexing_slicing,
    reason = "half length and nonempty median indices are in bounds"
)]
pub(crate) fn ramp_duration(profile: &[Option<u64>], cap: Duration) -> Duration {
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
    let startup_buckets = cap.as_nanos().div_ceil(PROFILE_BUCKET.as_nanos());
    let mut startup = profile
        .iter()
        .take(usize::try_from(startup_buckets).unwrap_or(usize::MAX));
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
            usize::try_from(whole_buckets(cap))
                .unwrap_or(usize::MAX)
                .saturating_sub(1),
        )
        .enumerate()
        .skip(start)
        .find(|(_, pair)| pair.iter().all(|cpu| cpu.is_some_and(|v| v <= level)))
        .map_or(cap, |(index, _)| {
            bucket_boundary(u64::try_from(index).unwrap_or(u64::MAX).saturating_add(2))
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
    profile_fits_timed(
        &running.iter().copied().map(ProfileDemand::timed),
        newcomer.timed(),
        Duration::from_secs(u64::from(horizon_secs)),
        pool_milli_cpus,
    )
}

pub(crate) fn profile_fits_timed<'a>(
    running: &(impl Iterator<Item = TimedProfileDemand<'a>> + Clone),
    newcomer: TimedProfileDemand<'_>,
    horizon: Duration,
    pool_milli_cpus: u64,
) -> bool {
    (0..=whole_buckets(horizon)).all(|index| {
        let step = bucket_boundary(index);
        let used = running.clone().fold(newcomer.at(step), |sum, job| {
            let demand = job.at(step);
            sum.saturating_add(if step.is_zero() {
                demand.max(job.live)
            } else {
                demand
            })
        });
        used <= pool_milli_cpus
    })
}
