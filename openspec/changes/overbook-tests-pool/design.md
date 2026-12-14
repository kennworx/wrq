## Decision

Use each pool's own 10- and 60-second load to gate overbooking. Lent-pool headroom continues to subtract 10-second busy use plus reservations for pending and newly placed borrowers. The tests pool also reserves CPUs for lent borrowers whose placement on the lent CPUs has not been confirmed. The profile ramp rule below applies to the tests pool only. Take the maximum of 10-second busy use and the summed member demand, not their sum: the job samples cannot be aligned to the busy window. Read stored run figures and ten-second profiles, excluding attempts with unknown or excessive contention before taking the configured number of attempts. Each pending or ramping member counts at its profile peak through 60 seconds ahead, or declared CPUs when the profile is unavailable. The ramp ends once two steps at or below the median of the later half have completed after the first above-median step, if any, subject to `ramp_max_secs`. Memory, queue order and quotas keep their existing rules. The ledger resamples load after candidate checks and before reserving CPUs. Pending overbooked starts prevent further overbooking until confirmation, the end of the ramp and the minimum settling interval. The ramp uses the attempt start once confirmed; the minimum interval uses the receipt time. Settled jobs count aggregate measured CPU, including sidecars, without capping it at the declaration. If headroom and settling both block, the waiting reason reports headroom first. Stats takes deltas of cumulative held and overbooked time and admission counts.

## Rollout — pending deployment

Deploy with the existing host config and load-aware admission disabled. Startup and
reload accept `overbook_cap`, ignore it, and log the deprecation. All new settings
have defaults, so after readiness the owner or Manager can change only `enabled`
to turn on admission by load. Older runners reject new keys before opening SQLite.
Add new keys only after all eligible fallback binaries understand them. Save the
shared-format file as `host.toml.pre-load` before adding keys and restore it before
recovering to an older build that cannot parse them.
