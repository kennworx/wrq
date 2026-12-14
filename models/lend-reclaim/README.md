# Lending, reclaim and the load freeze

This is a bounded model of the current rules, not a proposed scheduler or a
replay of the Rust code. It models one host ledger with a two-CPU general home
(the limit-mode tests pool), a two-CPU TLA home, three pool jobs (one opted-in CI)
and one TLA or Quint job. Both model kinds use the same CPU path. The model job
can start with one or both TLA IDs and can freeze and later ask for those same
IDs. Pool jobs keep their quotas when they move. Memory, disk, topology, queue
priority, history-only admission, restarts, and cross-host coordination are out
of scope. In particular, all memory and disk checks are assumed to pass.

| Invariant | Checked contract |
| --- | --- |
| `inv_exclusive` | The running model's actual IDs do not intersect any pool job's recorded cpuset. Sharing within a pool is intentional. A move in flight can still occupy its old IDs as well as its destination; all borrowers must clear before the grant. |
| `inv_reclaim_bound` | **At most seven service rounds** from reclaim selection to CPU grant (start or thaw): two rounds per borrower to issue and confirm its move, then one to grant. The invariant checks elapsed rounds plus outstanding move work. This is conditional on one service step per round, the next-round acknowledgements and a still-valid plan; it is not seven seconds or a production deadline. This counts only successful move and grant rounds after starts have settled. The separate reporting clock starts at selection, even if starts are unsettled. |
| `inv_admission_cap` | Admission fits the pool by declaration or uses a known sample with both averages strictly below 70%, no brake or settling hold, and projected use (including the newcomer) at most 85% of the chosen pool. The brake triggers at 90% avg10 and releases at or below 75% avg10 only with avg60 below 90% (or on missing data). |
| `inv_thaw_bound` | A fresh tests sample at or below 75% avg10 **with burst headroom** creates an obligation for the last-frozen job. The next service round must request that thaw, and confirmation must follow within two more rounds. A confirmation consumes freshness; another thaw needs another sample. |

**Measurement abstraction.** Sample inputs stand for complete, current 10 s and
60 s readings of the chosen CPU set (or missing data) and a representative
aggregate forecast of *reflected* jobs. That forecast stands for the sum of each
member's max of recent live peak and clean profile peak in the next 180 s,
with the conservative fallback when evidence is missing. `max(avg10 busy CPUs,
forecast)` avoids double-counting observed work. Start reservations not yet
reflected are additive. Overbooked start confirmation opens a settle window
on its pool even if the job exits; its expiry is separate from the action
abstracting the end of the ramp and coverage by a load sample. For thaw the
model sums max(peak, burst) for each active tests member, including unreflected
starts. Representative conservative peaks are at quota for unreflected starts
or under the part of the sample domain with high forecast, and at or below
burst otherwise. Burst values are at the half-declaration floor; the model
neither derives profiles nor simulates the 60 s ramp windows. The cap is an
**admission-time** check on those inputs, not a bound on actual future demand.
Ordinary starts can use the full declared capacity. The freeze uses later load
and picks the eligible job that most recently joined tests by overbooked admission
or confirmed reclaim, including CI. CI's separate
120 s cumulative escape, and changes to the set of eligible jobs from that
escape, are not modeled.

**Engine abstraction.** Confirmations are for the right attempt and cover all
of its containers, including CI task containers. Reclaim serializes moves and
keeps the target IDs fenced; no new admission or sample intervenes until the CPU
grant. Growth on model freeze is represented by a successful atomic repin.
Freeze/thaw controls serialize and take at most two service rounds to confirm.
Thaw eligibility is evaluated on sample arrival in this model, so if a member
exits and makes room after a sample, the obligation waits for the next sample.
These assumptions bound successful progress, not failure handling. The only
admission invariant is on **new** admissions: moving a borrower can overbook
tests without passing the gate. The reclaim trace checks that subsequent load
freeze can relieve the excess without delaying or undoing the model CPU grant.

## Differences and follow-ups

-: the deadline trace
  covers an unsettled direct start and repeated missing confirmation after a
  partial move. Expiry does not change either pool's CPUs or the model grant.
  Production reports after 60 seconds on the first service pass that still
  sees a selected, unconfirmed reclaim. This is not a runtime grant bound:
  synchronous local work can delay observation, and a retry or safe settlement
  must still confirm the IDs before use.
-: pool mode applies load
  freeze on each owning host. This model checks one host and does not model
  the owning-runner control and confirmation protocol across hosts.
- (enablement in
): enabling this lending
  policy on a host in pool mode is still rejected. This specification does not
  prove distributed placement, fencing or host isolation.

`just models-check` runs the fixed-seed simulation plus eight directed traces;
`wrq submit model-lend-reclaim` and `wrq wait <id>` run the native check alone.
