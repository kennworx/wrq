# Admission: shared CPUs, memory, time, overtaking, service timing and CPU IDs

One ledger with tests and lent pools of 8 and 6 model CPUs (16 and 12 pve
CPUs). Seven reusable slots represent successive jobs of size 1, 2 or 4
model CPUs. Priority then FIFO orders submissions until the age-first reservation
kicks in (the older rules keep priority then FIFO); the distinguished head's
age saturates after two scans in the untimed projections. The timed and
overtaking projections use the configured threshold. Other arrivals do not age
into CPU reservations. `tick` abstracts one `admit_if` scan, not the coordinator
service tick that repeats scans until
no job is granted. An unprobed fitting job starts its first probe and the scan
continues. A separate `probeReady` step allows a later scan to grant it. Known
image builds and retries are outside the model. The deployed switch hides the
unprobed head's age; the !1638 switch exposes it and can reserve even when a
fit would be deferred for the probe. Those historical projections protect every eligible
pool. The projections also model protecting a fitting route instead when the first
probe defers the grant and a second job can join the other pool without consuming it.

<a id="rust-action-mapping"></a>

| Quint action or rule | Rust counterpart |
| --- | --- |
| `submit` / priority then FIFO | `Ledger::submit`, `Ledger::order`, `Waiting::order_key` |
| `tick` / `candidates`, `pin`, `choose` | `Ledger::admit_if`, `pin_with_limited_pools`, `lent_before_tests_overbooking`; `Checks::allow` defers a fitting unprobed job and the scan continues |
| `probeReady` | The coordinator collects a successful probe in `image_admission::refresh` |
| `reservation` / `allowed` | `Ledger::refresh_reservations`, `cpu_reservation`, `pin_preserving_cpu_room`, `ReservedCpuRoom::permits`; `pool_memory_fits` guards activation and retention; coordinator `Checks::ready_queue_age_start` vs `cpu_queue_age_start` in !1638 |
| `fits` / `room` | `load_cpu_fits`, `actual_room`, `startup_reservations`, `uncertain_tests_use`; `shared_pool_wait` explains refusals but does not decide starts |
| `sample`, `use` | `observe_cpu_loads`, `update_load_brake`, `observe_recent_load_use` |
| `reflected`, `settle` | Untimed projections only: abstract completion of the ramp, coverage by both samples, and settle expiry |
| `timedDeadlineInit`, `requestProofTick`, `closeBurst`, `reconcileBurst` | At 120 s, the coordinator asks for proof, without releasing any grant. The deadline row starts with six unobserved grants and supplies timely non-start proof; the witness row reaches the ready 8-CPU head’s grant on the next scan. The historical ramp fixtures still include the measured start. The proof row explores delay, silence, non-start, cleaned-up completion and verified live execution. Replies stand for validated evidence from the owner; the projection batches six equal grants and does not model attempt numbers, runner clocks or the durable fence itself. |
| `timedDeployedInit`, `timedPendingInit`, `timedConfirmedInit`, `timedLateInit`, `timedLateStep` | Fixtures for missing, immediate, or late receipts. All use the !1638 head reservation (`fixed = true`). [`observe_load_profile`] records attempt time and measured use; [`confirm_pool_start`] records the receipt and begins overbook settling. These fixtures supply those facts, not a runner protocol or a guarantee of delivery. |
| `timedStep` | One fresh reading (`observe_cpu_loads_at`, `pool_load`, `update_load_brake`) and one `admit_if` scan per interval; rolling buckets stand in for the sampler's 10 s and 60 s windows. |
| `loadElapsed`, `beforeGrantDeadline`, `rampActive` | [`load_elapsed_ms`], [`grant_ramp_remaining_ms`], [`ramp_forecast`] in `crates/wrq-core/src/ledger.rs:3719–3773`: use the real start for the confirmed profile, fall back to the grant for an unresolved launch, and cap either at grant + `ramp_max_secs`. The model supplies the profile-derived duration, not the profile buckets, reclaim origins or sub-tick rounding. |
| `startNotInLoad`, `covered`, `startupCharge` | [`start_not_in_load`], [`pool_windows_cover`], [`startup_reservations`] in `crates/wrq-core/src/ledger.rs:3610–3706`: the grant cap also ends the unmeasured startup charge; the receipt still governs sample coverage. This does not end pending-overbook settling, release memory or a CPU grant, or resolve a launch. |
| Timed `settled`, `aged` | `pool_settling` and `settling_secs`; `cpu_reservation` compares durable queue age strictly against `reserve_after_secs`. |
| `finish` | `Ledger::finish`: release the CPU grant and its full memory charge |
| `overtakeInit`, `overtakeAgeFirstInit`, `overtakeStep` | TLC fixture and scheduling of existing operations: `Ledger::submit`, `Ledger::admit_if`, `Ledger::finish`, `observe_cpu_loads`. No new ledger action; queue age advances with the assumed scan interval. |
| `recordGrant` overtaking count | Observe the grant in `Ledger::admit_for_start` as it moves the selected job from waiting to running. The count is model-only. |
| `cpuRoutes` / `preferred`, including route 2 | `pin_with_limited_pools`, `pin_lent_pool`, `pin_exclusive`: prefer the shared route as above, then use exclusive lending only when lent pooling is off |
| `capFits` / `charge` | `Demand::resolve`, `exceeded_tmpfs_cap`: compare the applicable cap with the declaration after !1651; keep declared plus tmpfs as the grant. `preview_container_cap` does not preview a clamp for tmpfs jobs |
| `heldMemory` / `freeMemory` | `held_memory_mib`, `free_memory_mib`, `pool_memory_fits` with quota accounting; the exclusive branch of `pin_with_limited_pools` also uses free memory |
| `emptyCpuRoutes` / `emptyCapReason` | `check_tmpfs_cap` probes `empty_for_capacity`. Before !1651, `load_cpu_fits` could not get `actual_room` without a sample; !1651 uses `IgnoreLoad` on the empty ledger |
| `waitReason` / `tick` reason snapshot | `waiting_uses_pool` prefers a feasible pin; `memory_wait_reason` reports cap or host pressure. !1651's `tmpfs_cap_blocker` compares live pins with and without route caps. `obstacle` can fall back to generic `pool_wait_reason`; `Checks::allow` accounts for the image probe |
| `memoryDeployedInit`, `memoryFixedInit`, `memoryInit`, `memoryIncidentStep`, `memoryStep` | TLC fixtures, not additional ledger operations: choose the cap policy and lending mode, then exercise `submit`, `tick`, `reflected` and `finish` |
| `serviceTime` / `runnerEnds` | Elapsed time and runner outcome before the local coordinator observes it in [`collect_attempt_calls`]. The idle wait in [`serve_inner_with_poll`] does not bound the preceding work. |
| `settleEnd`, `serviceScan`, `publishAfterScan` / `snapshotAge` | [`publish_settlement`] publishes durable settlement, [`admit_ready`] admits from the live ledger, and [`serve_inner_with_poll`] publishes the pass's list; [`ListSnapshot::age_ms`] measures age since capture. |
| `queueId`, `tryId`, `endId` / `pickIds` | `Ledger::submit`, `Ledger::finish`, and [`pin_with_limited_pools`]: [`pin_exclusive`] and [`topology_loan`] exclude held IDs; [`pin_lent_pool`] checks the CI switch and `lent_kind_fits` on the candidate cpuset. |
| `growIds` | [`lend_reclaim::widen`] uses `lent_pool_growth` and `apply_lent_pool_growth` to replace each live lent share's recorded cpuset with all idle TLA IDs. |

The Rust links for service timing and CPU IDs are pinned to the revision with
 included, so later line shifts do not change the symbols they point to.

[`collect_attempt_calls`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/service.rs#L1969
[`serve_inner_with_poll`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/service.rs#L826-L853
[`publish_settlement`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/coordinator.rs#L1672
[`admit_ready`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/service.rs#L2017
[`ListSnapshot::age_ms`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/jobs.rs#L189
[`pin_with_limited_pools`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3126
[`pin_exclusive`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3193
[`topology_loan`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L2909
[`pin_lent_pool`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3053-L3107
[`lend_reclaim::widen`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-coordinator/src/lend_reclaim.rs#L372

The [generated queue results](RESULTS.md#queue-results) cover every declared
admission configuration on the same packaged sources, including the timed,
overtaking, service and CPU ID projections above.

Room is target minus busy, ramp and staged borrowers, clamped to zero; an
empty quiet pool gets its full size. The larger sample window and represented
covered use compete for the busy term, not add to it. In an active ramp, a job
charges its unmeasured remainder in addition to measured use. Measured use
stays additive until covered, even if the grant cap has already ended the
ramp. The staged input combines use and unmeasured reservation. The untimed
projection does not simulate window timing. Neither projection derives
startup profiles or changes load between selection and confirmation. The timed
projection takes ramp length as an input up to the cap. It does not model
`ramp` ending a ramp early after `observe_recent_load_use` finds a complete
quiet 60-second window and a quiet remaining profile. Omitting that early
release is conservative for the upper bound. Both pools use load admission.
Per-job use is below its declaration, but a pool sample may exceed the jobs'
summed use.

### A fitting alternate pool

The projection starts with one 8-CPU tests member and no lent member. At the
later sample (44.4% tests, 21.9% lent), there are 6.5 and 7.6 CPUs of actual
room when no ramps or staged borrowers are charged. A 4-CPU gate can fit either
pool before the reservation checks; an aged 8-CPU request fits neither. In the
fixture, the latter reserves both partial rooms, even against the gate's higher
priority. The actual live gate's blocker was not recorded in that sample.

With lent quiet and tests at 5.7 CPUs of room, a ready 8-CPU head must start
on lent (`inv_available_head_starts`). The deployed scan already did this if
image-ready. It fails `inv_non_delaying_start` while the head is deferred for
its first image check: it reserves both pools and refuses a ready 2-CPU tests
job even though the lent route fits the head. The fixed scan chooses a fitting
route (`inv_reservation_uses_fitting_pool`) and permits the other start when it
leaves that route and sufficient memory. The model uses quota memory and does
not model log reserve or load changing between a pin and its confirmation;
those checks belong to the ledger. In `model-admission-alternate-memory`, the
head fits tests and quiet lent has room for both CPU declarations, but each
job fits memory only on its own. `inv_shared_budget_preserved` requires the
waiter to stay queued; [the earlier rule violated it](https://wrq.pve.local/api/jobs/de0e93064d3c7ed3c002f4f243a7ec3d1114f5b135dd18c418f87874df934ca5/log/raw).

The separate post-deploy fixture (`model-admission-four-lent-ids`) gives the
4-CPU head zero tests room and four lendable IDs at 2.7% load. At the 85%
target, the lent pool has about 3.3 CPUs of room: the head must wait. The
same empty pool at zero load has four CPUs of room, and the head must start
there.

### Near-fit trade-off

[`near_fit.qnt`](../admission-near-fit/traces/near_fit.qnt) holds the tests-pool target at 13.6 CPUs
and busy use at 5.8. The oldest 8-CPU waiter cannot start in the 7.8 CPUs of
room. A higher-priority 4-CPU gate fits, finishes, and is replaced before each
of the first 60 scans. At scan 61, reserving blocks the next gate rather than
spending the protected room. The [reservation trace](traces/near-fit-reserve.itf.json.gz)
violates unconditional work conservation. The [backfill trace](traces/near-fit-backfill.itf.json.gz)
starts that gate instead, leaving the head 3.8 CPUs during the gate's startup
and violating `inv_bounded_overtakes` (61 > 60). The implementation keeps the
reservation; load placement and the age rule are unchanged.

To reproduce both expected violations from the repository root:

```sh
quint run models/admission-near-fit/traces/near_fit.qnt --init nearFitInit --step nearFitReserve --max-samples 1 --max-steps 62 --invariants inv_safety inv_near_fit_work_conserving
quint run models/admission-near-fit/traces/near_fit.qnt --init nearFitInit --step nearFitBackfill --max-samples 1 --max-steps 62 --invariants inv_safety inv_bounded_overtakes
```

### Timed bounds

The timed projection isolates one tests pool and a ready 8-CPU head (lent is
ineligible). The head has sufficient memory and no competing grants. After the
fixture's initial event the pool stays at 5% load (the slow window can take time
to reflect that). A start of the head means a ledger grant, not a process launch.
Each 10-second interval has a fresh sample and a scan, which is stronger than weak
fairness alone: weak fairness says a scan eventually runs, not how soon.
Missing samples, new ramps, runtime probe delays and a pool whose sustained load
leaves less than 8 CPUs of room are not covered by the passing bound.

| Setting or window | Ticks | Seconds |
| --- | ---: | ---: |
| Fast sample bucket | 1 | 10 |
| Slow sample / coverage after receipt | 6 | 60 |
| `settle_secs` after overbooked receipt (also the default startup sample grace) | 3 | 30 |
| `ramp_max_secs` | 30 | 300 |
| `reserve_after_secs` | 60 (eligible at 61) | 600 (first eligible tick: 610) |

`inv_bounded_head` checks a grant by **31 ticks (310 s)**:
`max(30 ramp, 6 sample, 3 settle) + 1 scan`. In the full-ramp witnesses,
state 32 records the result of scanning at 300 s. The 600-second head reservation threshold does not decide
these timed outcomes: there are no younger jobs. `timed_reservation_ageTest`
separately checks the strict age threshold.

| Queue row (`model-admission-ramp-…`) | What it checks | What it does not claim |
| --- | --- | --- |
| `deployed` | legacy counterexample: no grant clock, so five unmeasured starts stay at elapsed zero and the head misses the bound. The [original TLC trace](traces/pre-1692-burst.tlc.gz) is retained as the regression. | Not evidence that the live burst lacked receipts. |
| `pending`, `start` | Same six 2-CPU grants and no receipts on 16 CPUs, with the merged grant cap. The bound passes and the separate witness requires the 8-CPU head's grant on the expiry scan. | The grants in the burst did not overbook. This does not waive the separate settling veto for an unresolved overbooked start, or establish how much CPU a still-unobserved job will use. |
| `confirmed` | The bound with receipts available at the initial event, varying prior load, profile duration, overbooking and queue age. | No bound for arbitrary receipt delays, busy arrivals or missing scans. |
| `late-start` | A 6-CPU grant at 0 s is confirmed with a real start at 200 s; the remaining profile holds 5.6 CPUs through the 290 s scan. The 8-CPU head must wait, then is granted on the 300 s scan. | A witness for this timeline, not a general bound for launch or confirmation latency. |

The timing of confirmations, job sizes, CPU eligibility and readings are
fixture choices, not facts recovered from the incident. See
[RESULTS.md](RESULTS.md#timed-checks-1655) for the accounting in both runs.

[`load_elapsed_ms`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3726-L3736
[`start_not_in_load`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3651-L3665
[`grant_ramp_remaining_ms`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3719-L3724
[`ramp_forecast`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3750-L3773
[`pool_windows_cover`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3701-L3706
[`startup_reservations`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L3610-L3636
[`observe_load_profile`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L763
[`confirm_pool_start`]: https://git.pve.local/sergey/wrq/src/commit/80bdb1bcfbdef81d4f412ca5b9a2db8e7cf53c40/crates/wrq-core/src/ledger.rs#L793

### Overtaking bound and its limit

An overtake is a grant to a job submitted *after* the tracked job, while the
tracked job is still waiting. Slot 0 is always submitted first and never reused
in this projection. Slot 1 can be reused only after its previous job finishes,
so each counted grant belongs to a distinct younger submission. Its priority
can change on every submission: `-1`, `0`, and `1` represent all three possible
comparisons to the older job. Both jobs are image-ready and tests-only. Memory
fits; steady samples leave exactly enough room for the smaller job. The
readings can become quiet at reservation age, allowing the head to start.
Finishes release the grants entirely; when readings become quiet, the head
fits even with the last small grant fully charged. The outcomes do not depend
on how an unresolved ramp expires.

One scan can grant at most one job. With scans at 10, 20, … seconds from
submission, `K = floor(reserve_after_secs / 10 s) = 60`: sixty scan ticks
(**600 seconds**) before protection can activate. The strict `>` test makes
tick 61 (**610 seconds**) the first scan eligible to reserve. This is a
candidate bound for the projection, not a bound on the deployed coordinator,
which can perform multiple scans in a service tick. The model saturates age at
61 because older ages do not change the reservation decision.

`inv_bounded_overtakes` **fails on the legacy rules**. The reservation
protects the first eligible job in priority/FIFO order, not necessarily the
oldest submission. A newly queued higher-priority job goes first; at this
point in the trace it is too young to reserve, and the older job has no
protection. That stream can repeat indefinitely. The earlier priority
liveness trace even does so on quiet pools where the older job fits. The
reservation is also a CPU-room rule, not a general prohibition on later grants:
a later job can use a route the head cannot use or leave its room intact. No
unconditional bound on all younger starts follows from enabling it.

With, priority still orders jobs through scan K. From scan K+1, the
oldest eligible job takes precedence and reserves room regardless of the
arrival's priority. In this projection only slot 0 can reach the age
threshold, so no age tie is possible. At the steady sample the arrival
cannot preserve the reserved room; when the sample becomes quiet both
could fit, but the reservation puts the older job first. This is the
`model-admission-overtakes-age-first` check of `inv_bounded_overtakes`.
The `model-admission-overtakes-age-first-start` witness reaches the older
job's grant while a higher-priority arrival is waiting after exactly K
prior overtakes. It proves reachability, not a deadline under sustained CPU
pressure or in a pool with different eligible routes. The older
`model-admission-overtakes-start` witness only reaches a grant after K
overtakes, without requiring a higher-priority job to be waiting. See
[RESULTS.md](RESULTS.md#bounded-overtaking-1656).

### Memory bounds

Each job carries declared memory and tmpfs in MiB. Each grant holds their sum
until `finish`. Free memory is usable (already net of reserve) minus those
charges. The tests and lent pools share the 8,192 MiB cap. The optional
exclusive path replaces lent pooling and has its own 10,240 MiB cap; CPU
eligibility and remaining capacity stand in for the available exclusive IDs.
A head must fit the pool cap and free memory to reserve shared CPU room,
including when it already held a reservation. The model does not encode
`SmallestBlocked` when lent pooling is off. The reservation-release trace
checks its premise explicitly: both grants that skip the blocked 8-CPU head
ask for 4 CPUs. The final grant fits 9.6 CPUs of tests room but would not fit
alongside a retained 8-CPU reservation.

The cap cases concern jobs with tmpfs, which are not clamped. The CPU-only
cases declare 1,024 MiB with no tmpfs and do not hit either cap. The model
starts at the waiting ledger: it does not model submission-time rejection,
quota clamping, history-based memory, log reserve, storage, hold, freeze,
reclaim, topology, config reloads or other host-selection constraints.
`combinedCap` selects the pre-!1651 comparison and diagnostic path. The live
ledger has a quiet sample, but the old cap check's fresh ledger does not. Its
CPU-only pin therefore cannot select the tests pool, so it misses the cap;
if an exclusive CPU-only pin fits there, the old check can still name that cap.
When neither this check nor the live memory check explains the pool refusal,
`obstacle` falls through to a generic pool message. `explains` counts that as
silent: it does not identify the refusing term. Reason labels abstract
production text and describe the state before the scan's grant.

### Service timing and CPU IDs

`admission_service` separates runner exit, durable settlement, admission, and
publication. The fixture is one local coordinator with one full tests-pool slot
and an image-ready waiter that needs the slot. A grant, not a container launch,
is the start. The nominal service period P is one time unit; the candidate
staleness bound B is two. These are model inputs, not measured durations or
configured SLAs. The model allows the loop to miss a nominal period and lets a
runner end remain unobserved. It does not model the cause of a stall, time to
save, age of load readings, image probes, or remote placement. Durable
settlement and its list publication are one action; the model does not claim
that they are instantaneous in Rust.

- `inv_live_admission` passes: a scan takes its input from the live ledger at
  scan time, not from the published list. The directed witnesses grant while
  the published list is old, and refuse while an unobserved exit still holds
  the slot. This does not prove the live ledger has observed every runner event.
- `inv_running_listing` fails: B can elapse after a runner exit while the
  previous list still shows Running. This is a **pre-settlement** delay, not a
  claim that the publication fix fails after settlement.
- `inv_service_deadline` fails: a waiter can miss P+B from the runner exit that
  physically frees the slot. The directed traces reach a late grant both
  after delayed settlement and after a delayed scan on an already free ledger.
  No absolute deadline follows from the idle wait alone.

`admission_ids` isolates CPU routes on one known hybrid host. A tests share
holds ID 0 and leaves no tests room; the TLA side has complete single-thread
cores with IDs 1 (efficiency) and 2 (performance). Model jobs ask for one ID.
One container declares over the shared cap with tmpfs but fits the exclusive
cap. The other fixtures are an unrestricted container, a performance-required
container and CI. Each submits at most once. The projection checks candidate
pins, not which waiting job is chosen; host memory and remaining capacity fit
otherwise legal pins. It does not model tests overbooking, unknown topology,
config reload, freezes, reclaim, or delivery of cpuset changes to Docker.

- `inv_exclusive_ids` passes for ledger grants: live exclusive IDs stay
  disjoint from tests, live lent shares and other exclusive grants. Both TLA
  and Quint wait when the lent share holds both candidate IDs and start on
  distinct IDs after it ends. An eligible over-cap container starts on an
  exclusive performance ID with lent pooling off.
- `inv_lent_entry` passes. CI waits with `lend_ci_as_pool` off and starts
  with it on. A performance-required container waits on mixed idle IDs but
  joins once all candidate IDs satisfy its requirement.
- `inv_lent_kind_after_growth` fails on the same deployed rules. Growth
  records the newly idle efficiency ID in a running performance-only job's
  lent cpuset without repeating the entry check. This is a ledger-level
  finding, not a confirmed Docker update or a pve incident.

 measured the coordinator
at 191% of one CPU over 30 s on pve. No conversion from that measurement to
per-pass latency is assumed here.

## What is checked

- `inv_safety` checks eligible grants, declaration occupancy bounded by the
  pool plus still-live **certified** overbooked grants, and the room and overbook
  conditions at the most recent grant. The pre-grant check independently
  requires room, eligibility, no brake, both windows below the overbook
  threshold, and no settling hold or unreflected overbooked start. Production
  load admission has **no fixed declaration cap** independent of use. The
  certificate applies at admission, not to future load.
- `eventually_starts` states the requested all-job property with weak fairness
  on scans and each job's finish, assuming that a pending first probe eventually
  succeeds. Reusing a slot requires a distinct nonwaiting state first. The native `head_starts` projection checks the head under
  same-priority replacement arrivals and fixed load observations. A tick bit
  makes even a no-grant tick count for weak fairness. Weak fairness on ticks
  and finishes alone cannot guarantee favorable load or keep higher-priority
  arrivals from passing a lower-priority job.
- `inv_fits_next_tick` asks the literal CPU-only question: in one scan, does
  every waiting job that fits by declaration and the normal load gate start?
  It can fail, because one scan grants at most one job and a provisional fit
  can go to the image check. The traces distinguish a ready selected head from those
  cases rather than treating all empty-pool reports as admission failures.
- `inv_host_memory`, `inv_pool_cap` and `inv_exclusive_cap` extend `inv_safety`:
  held charges cannot exceed usable host memory, and shared and exclusive
  grants must respect their declaration caps. The fixed memory projection
  exhaustively explores two reusable slots, three ready tmpfs demands, quiet
  readings with startup ramps, and both lending modes.
- `inv_no_silent_wait` checks each job left behind by each scan, including ones
  deferred for a probe or preceded by the selected job. `starts_or_explained`
  independently checks under weakly fair scans that each waiting job reaches
  either a grant or a named reason. It does not promise a start while blocked.

| Directed trace | What it shows |
| --- | --- |
| `live_shape_deployedTest` / Rust `live_shape_deployed` | Full tests declarations and half-busy lent pool. Each of the five running members finishes and a younger small job starts in its place. The same abstract state repeats with the aged head still waiting. |
| `live_shape_fixedTest` | The same first replacement waits. Two tests members end, the head reaches its first probe, and a scan after probe completion starts it. This is the nonvacuous witness. |
| `fits_deployedTest`, `fits_fixedTest` | Idle pools fit an unprobed head, but that scan launches a probe instead of granting it. Neither revision meets the literal CPU-only property. |
| `probe_handoffTest` | With 10 pve CPUs of tests room and 7 lent, the deployed scan probes the head and admits a younger 4-CPU job, dropping tests room to 6. With !1638 the reservation holds the younger job while the head is probed. |
| `unsettled_overbookTest`, `unsettled_certificateTest` | A second overbook waits for reflection and settle expiry despite actual room. Forcing it through while the first is unreflected yields an over tag but no certificate, and the safety invariant fails. |
| `ready_idleTest`, `busy_slow_windowTest` | 's reason change does not change CPU admission: a ready head starts on idle readings; a busy slow window can reject it while a smaller job fits. Neither sequence establishes the original live blocker. |
| `timed_burst_pendingTest`, `timed_late_confirmationTest` | Unconfirmed startup charge expires from the grant; the late confirmed profile uses the real start but still cannot extend that deadline. |
| `timed_slow_windowTest`, `timed_reservation_ageTest` | Check a busy slow window after settling expires, strict queue age, and coverage only after 60 seconds. |
| `overtaking_reservation_ageTest` | A younger equal-priority grant counts on the 600 s scan. At 610 s a new equal-priority arrival is held for the head, which starts once room returns. |
| `priority_streamTest` | Even with !1638, continual higher-priority arrivals can keep a CPU-fitting head waiting, while ticks run and each admitted small job ends. |
| `service_old_list_live_grantTest`, `service_unobserved_end_refusesTest` | With the published view past its staleness bound, a scan grants if the live ledger has room and waits otherwise; settlement and a later scan can grant too late. |
| `ids_exclusive_stops_at_lent_idsTest`, `ids_exclusive_loan_above_capTest` | Live lent IDs prevent exclusive TLA and Quint pins; both start once the IDs are released. An above-cap container takes an eligible exclusive loan with the lent pool disabled. |
| `ids_lent_entry_and_growthTest`, `ids_lent_ci_opt_inTest` | Both pass and refusal at lent entry are reachable. Growth after a model job ends can expand an already admitted borrower onto an ID prohibited at entry. |
| `tmpfs_deployed_silent_waitTest`, `tmpfs_pool_startTest` | The old rule leaves an 8,192 MiB declaration plus 2,624 MiB tmpfs waiting silently despite an idle 16-CPU tests pool. The fixed rule starts the same 8-CPU job and charges 10,816 MiB against usable memory. |
| `tmpfs_host_memory_waitTest` | With the first grant reflected and CPU room available, the second identical job waits for host memory and starts after the first releases its charge. |
| `tmpfs_cap_routesTest` | A declaration over the pool cap waits with a pool cap reason, or starts on exclusive IDs if that route fits. When CPU room leaves only the exclusive route and its cap is too low, the reason names that cap. |
| `tmpfs_deployed_names_exclusive_capTest` | An exclusive CPU-only pin needs no load sample on the empty ledger, so the old check can still report the exclusive cap. |
| `cap_blocked_head_does_not_reserveTest`, `memory_blocked_head_releases_reservationTest` | A head blocked by the cap cannot acquire CPU room. A head that held CPU room relinquishes it when an exclusive grant consumes the memory it needs. A fitting job can then use the tests pool in both cases; in the exclusive-mode trace, both jobs that skip the head ask for strictly fewer CPUs. |

`just models` (also the `models` gate step) typechecks and simulates safety,
then runs the directed traces. For TLC through the queue, `wrq submit
model-admission-deployed` expects the named liveness violation and `wrq submit
model-admission` checks the !1638 projection. `wrq submit
model-admission-priority` expects the all-job liveness violation on !1638
under higher-priority arrivals. The `model-admission-memory*` jobs check
memory safety, refusal explanations and reachability, including the deployed
silent wait. See [RESULTS.md](RESULTS.md) for configurations and the trace.
Submit the `model-admission-ramp-*` jobs listed under [Timed bounds](#timed-bounds)
for the historical violation, the passing bounds and the two expiry witnesses.
Submit `model-admission-overtakes-deployed` for the priority-mix
counterexample and `model-admission-overtakes-start` for
its exact-K witness. Submit `model-admission-service`,
`model-admission-service-late`, `model-admission-service-running`,
`model-admission-cpu-ids` and `model-admission-cpu-growth`. Wait
for each returned id with `wrq wait <id>`. Do not run Quint natively on the
host. See [the results](RESULTS.md#service-timing-and-cpu-ids-1657) for
verdicts and traces.
