# admission results

[Model, properties and how to rerun](README.md). Depth is TLC's search depth;
witness steps count transitions from the initial state. Time is the queue's
recorded run time in seconds. See [the queue results](#queue-results) for
current job IDs and raw traces.

2026-12-09: This table combines the CPU, memory and tmpfs, timed ramp,
overtaking, service timing, and CPU ID checks in one table. The deployed CPU
rows show starvation with a hidden probe age or a stream of higher-priority
arrivals. The fixed memory check covers host safety, route caps, and both
per-scan and temporal explanation properties in both lending modes. Its
witnesses distinguish a pool grant with tmpfs, host-memory refusal, and an
exclusive grant above the pool cap. The notes below explain traces from the
individual checks; the generated table records the current queue runs. The
ramp rows change by design. Comparing configuration and verdict, property or
witness (excluding trace paths and step counts) found no differences in the
15 non-ramp rows. requires one stitched table generated against one
packaged source set, and isolates models, not rows. The non-ramp queue
evidence was therefore refreshed too: `model-admission-memory-pool-start`
took a different valid path (3 steps instead of 2), reaching the same pool
grant. No non-ramp policy changed.

## Deployed memory counterexample

Replay `wrq wait --replay 7e8787cdabbcbb252f01e587567a40210cb1af04894953988b2e4f0159b05343`.
The live 16-CPU tests pool has a quiet sample throughout, its cap is 8,192 MiB,
and all 20,480 MiB of usable memory are free. The fresh empty ledger used to
check the cap has no sample, so its CPU-only pin cannot resolve the pool path.
With no host pressure, the old diagnostic falls through to a generic pool
message, which does not explain the cap refusal. TLC visits:

| State | Transition | Job 0 | Reason |
| --- | --- | --- | --- |
| 1 | init | not queued | — |
| 2 | submit 8 CPUs, 8,192 MiB declared and 2,624 MiB tmpfs | waiting | not yet scanned |
| 3 | first scan compares 10,816 MiB with the 8,192 MiB cap | waiting; `silent = {0}` | generic tests-pool message |
| 4 | head age saturates; the cap prevents a reservation (`reserved = -1`) | waiting | generic tests-pool message |
| 5 → 6 → 5 | fair loop of scans alternating `tickBit` | waiting without a reservation | generic tests-pool message |

Under the fixed rule the same job starts on its first scan: the cap sees
8,192 MiB, the host is charged 10,816 MiB, and 9,664 MiB remain. A second
such job with CPU room cannot fit in that remaining memory. It reports the
host-memory term instead of starting or silently waiting.

## Timed checks

2026-12-10: The start confirmation deadline row starts with six unobserved
grants and requests proof at tick 12 (120 s) without releasing them. Once the
owner proves non-start, the jobs requeue behind the ready 8-CPU head. The
proven-head witness reaches its grant on the next scan. The proof row
explores missing and delayed replies, including live reconciliation and
release after cleaned-up completion. The historical measured burst and
violation trace below remain unchanged.

2026-12-09: The legacy rules still give a counterexample. On the merged
rules the same burst passes without receipts, and the expiry witness requires
an actual grant on the 300 s scan. A second witness reaches that same scan
with a late-confirmed start. The confirmed-burst row varies the prior load,
profile duration, queue age and settling state.

### Deployed counterexample

The [original TLC trace](traces/pre-1692-burst.tlc.gz), from job
`8aba0bbd9a0d527225581fe509c6b3c52d6d3f8da84912ecd90101a949bf6369`,
violates `inv_bounded_head` at state 32. The historical configuration in the
current table reproduces the violation.
The timed fixture starts immediately after a burst of six simultaneous 2-CPU
starts on the 16-CPU tests pool. Both samples read 5% (0.8 CPU). One start has
measured use of 0.6 CPU but no confirmation, so its use is still charged as
uncovered. The 8-CPU head is ready and cannot use lent in this replay.

| TLC state | Elapsed | Tests-pool accounting and head |
| ---: | ---: | --- |
| 1 | 0 s | `13.6 target − (0.8 sampled + 0.6 uncovered) − 11.4 ramp = 0.8 CPUs` of room. The head waits. |
| 2–30 | 10–290 s | A fresh sample and scan in each interval; no pending start has confirmed. The room still cannot fit 8 CPUs. |
| 31 | 300 s | The measured start's ramp expires, but five unmeasured ramps still lack time origins. Room is `13.6 − 1.4 − 10 = 2.2 CPUs`. |
| 32 | 310 s | The next scan also leaves the head waiting, violating the 31-tick deadline. |

This trace does not establish whether the actual burst lacked confirmations.
Before, [`load_elapsed_ms`] could keep a pending, unmeasured start at
bucket zero, and [`start_not_in_load`] could independently retain a startup
charge without a confirmation.

### Grant-time cap

On the merged rule, the same state 31 has `13.6 − 1.4 = 12.2 CPUs` of room:
the 0.6 CPU of uncovered measured use still counts, but no unmeasured startup
charge survives grant + 300 s. State 32 records the 8-CPU head's grant on the
300 s scan (the model advances the clock to 310 s after scanning).

The late-start witness grants a 6-CPU job at 0 s. At 200 s the container
starts and is confirmed, and the fixture measures 0.4 CPU. The profile clock
starts at the real start, not at grant. Through the 290 s scan the startup
charge is still 5.6 CPUs, leaving at most 7.2 CPUs of room; the 8-CPU head
waits. At 300 s the grant cap ends the charge even though the profile is
still within its ramp duration. The scan grants the head. See the
[Rust mapping and limits](README.md#timed-bounds). No Rust rule changes here.

[`load_elapsed_ms`]: https://git.pve.local/sergey/wrq/src/commit/0568ec9cf2c2f9fbc810e662f0ea55745b233c98/crates/wrq-core/src/ledger.rs#L3702-L3710
[`start_not_in_load`]: https://git.pve.local/sergey/wrq/src/commit/0568ec9cf2c2f9fbc810e662f0ea55745b233c98/crates/wrq-core/src/ledger.rs#L3638-L3647

## Bounded overtaking

### Deployed counterexample (first run)

[Original TLC trace](traces/pre-1713-overtakes.tlc.gz), from queue job
`31ca5f014df643ad861ac3bd25dcd6ef0f05a3ac6b4642a0fcf52cb0f9d8e647`:
`inv_bounded_overtakes` fails on the deployed !1638 rules (22,088 distinct
states, 118,994 generated, search depth 185). The head is ready, eligible only
for tests, and needs 8 pve CPUs; steady readings leave room for a 4-CPU arrival.

| TLC state | Scan age | What happens |
| ---: | ---: | --- |
| 1 | 10 s | Head is the only waiting job; count is zero. |
| 2–179 | 10–600 s | New lower or equal priority jobs submit, receive grants and finish in the reused slot. |
| 180 | after 600 s scan | The 60th younger job starts; the age is now 61 for the next scan. |
| 181–182 | 610 s | That grant ends and a fresh higher-priority job submits. |
| 183 | after 610 s scan | The younger job is first in priority order, so `reserved = -1` and the head is still waiting after grant 61. |

This is not just a one-grant delay. Finish the younger job and repeat its
submission and grant before each scan. Age has saturated; the only progress
is the younger grants. The check stops at the first violation, but nothing in
the admission rule stops the stream there. The earlier priority liveness
counterexample also shows that the stream can starve a head even when it fits
on every scan.

A subsequent counterexample takes one extra scan without a grant before
reservation age, then takes two higher-priority grants to reach 61 overtakes
at state 184. In the witness, state 180 records grant 60 on the 600 s scan.
The tests readings become quiet at state 181; at state 182 the head gets its
grant on the 610 s scan with the count unchanged. Neither run changes the
ledger policy.

### Age-first reservation

The `model-admission-overtakes-age-first` row checks the K-overtake bound
with a fresh arrival of any priority on each scan. The accompanying witness
requires the waiting higher-priority arrival to lose the scan to the older
job after K previous overtakes. Both checks use the same transitions as the
historical counterexample, with age-first reservation enabled. TLC checked
21,254 distinct states for the bound and found the start witness in 183
transitions. The shared model input changed, so the generator refreshed
queue evidence for the historical checks too; their verdicts are unchanged.

## Service timing and CPU IDs

### Service counterexamples and witnesses

The first five states are common to the two counterexamples. The clock units
are synthetic (P=1, B=2); the trace does not explain what caused the pause on
pve or predict its duration.

| State | Time | Runner, coordinator and published view |
| ---: | ---: | --- |
| 1 | 0 | Incumbent runs and holds the whole slot. Waiter is image-ready. |
| 2 | 0 | Incumbent exits at the runner; the coordinator has not settled it. |
| 3–4 | 1–2 | Nominal scans can be missed. Both the live ledger and the list still show the incumbent as Running. |
| 5 | 3 | Published list still shows Running, past B from exit. `inv_running_listing` fails. |
| 6 (deadline run) | 4 | No grant, past P+B from the physical release. `inv_service_deadline` fails. |

The list case models the gap **before** durable settlement. The deadline case
models a stalled service pass, not time from admission to launch. See the
[Rust action mapping](README.md#rust-action-mapping) for the counterparts. A
[queued directed run](https://wrq.pve.local/api/jobs/a8e946fc07a24e6aa0f3dadf849e853e/log/raw)
adds both outcomes of `admit_ready`: at time 3 the live
ledger still holds the slot, so a scan refuses; after settlement at time 4 a
scan grants. In a second trace the coordinator settles at time 1, then stalls
until time 4. It grants on the free **live** ledger while the list is three
units old and has not published the grant. These are witnesses for the passing
live-input check, not a promise that the live ledger or load sample is current
with the runner.

### CPU route witnesses and growth counterexample

The directed traces show TLA and Quint refused while a lent borrower holds
both IDs and granted distinct IDs after it releases them (`pin_exclusive`).
They also reach an above-cap exclusive container loan (`topology_loan`). CI is
refused and granted with its lent switch off and on, respectively. A
required-performance borrower is refused when the idle IDs are mixed and
admitted when only the matching ID is idle (`pin_lent_pool`). These checks
cover ledger grants, not runtime cpusets or reclaim.

| Growth state | What happens |
| ---: | --- |
| 1–3 | A TLA job queues and takes efficiency ID 1 exclusively. |
| 4–5 | A performance-required container queues and joins the lent pool on performance ID 2. The entry check passes. |
| 6 | The model job ends. ID 1 becomes idle; the borrower's share is still `{2}`. |
| 7 | `lend_reclaim::widen` records `{1, 2}` on the borrower. The recorded cpuset now includes a disallowed kind. |

The failure is after entry, not a failure of `lent_kind_fits` at entry or an
exclusive-ID overlap. This shows what the ledger requests on a known hybrid
layout, not that Docker applied it or that the layout was present on pve.
 measured 191% of one CPU
for the coordinator, over 30 s; it is not a parameter or a result of this model.

## Queue results

Regenerate with `just models-results admission`.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-admission` | passes | 3912 | 36515 | 18 | 20 s | `83b05fc9e8bd` |
| `model-admission-alternate-memory` | passes | 9 | 12 | 7 | 16 s | `eaabc69ecee7` |
| `model-admission-cpu-growth` | fails as headed (`inv_lent_kind_after_growth`) ([raw trace](https://wrq.pve.local/api/jobs/5f695ef4127afea020196b47cb7b5b4b88e6c43a649673210db6021e70b0f13f/log/raw)) | 1590 | 9754 | 7 | 14 s | `5f695ef4127a` |
| `model-admission-cpu-ids` | passes | 10066 | 108272 | 19 | 10 s | `c113e4684cc5` |
| `model-admission-deployed` | fails as headed (`head_starts`) ([raw trace](https://wrq.pve.local/api/jobs/b77931a09b8f9cada70e9ad4e7402eb4686d6e642d0d6b6f75e46229739206bb/log/raw)) | 4014 | 31257 | 12 | 18 s | `b77931a09b8f` |
| `model-admission-four-lent-ids` | passes | 8 | 12 | 4 | 9 s | `6fa2e0e38100` |
| `model-admission-idle-deployed` | fails as headed (`inv_non_delaying_start`) ([raw trace](https://wrq.pve.local/api/jobs/0311c0b3a637aa4418cc5fea3eb3954803202cf1f375f2d53147258ab56a80d1/log/raw)) | 6 | 6 | 3 | 11 s | `0311c0b3a637` |
| `model-admission-idle-fixed` | passes | 20 | 30 | 6 | 10 s | `e28c04d7c719` |
| `model-admission-idle-gate` | passes | 10 | 14 | 5 | 10 s | `8cf892f741b5` |
| `model-admission-memory` | passes | 960 | 8444 | 11 | 19 s | `634aee47b432` |
| `model-admission-memory-deployed` | fails as headed (`starts_or_explained`) ([raw trace](https://wrq.pve.local/api/jobs/e81ce0a4efb62bff1b3c15f19cc55aa3740623fceae6478be0c29e7802bc0cca/log/raw)) | 8 | 11 | 5 | 10 s | `e81ce0a4efb6` |
| `model-admission-memory-exclusive-start` | witness `exclusive_start` reached in 2 steps ([raw trace](https://wrq.pve.local/api/jobs/11f9b0f0b010315c4181faf4354df0109ce05f1bc3f6cdb138367627e5123ea0/log/raw)) | 79 | 161 | 4 | 9 s | `11f9b0f0b010` |
| `model-admission-memory-host-wait` | witness `memory_wait` reached in 5 steps ([raw trace](https://wrq.pve.local/api/jobs/9792fdc43afe91a36087dad77d4395e9812a6114483025d67734c37200e4a6eb/log/raw)) | 237 | 1353 | 7 | 10 s | `9792fdc43afe` |
| `model-admission-memory-pool-start` | witness `pool_start` reached in 2 steps ([raw trace](https://wrq.pve.local/api/jobs/bea775ad5abdc2604369231e4da7bb91a219215d879b2be15d7fc00605398a93/log/raw)) | 6 | 7 | 4 | 8 s | `bea775ad5abd` |
| `model-admission-overtakes-age-first` | passes | 21254 | 112113 | 185 | 11 s | `d5bb94decb22` |
| `model-admission-overtakes-age-first-start` | witness `start_ahead_of_priority` reached in 183 steps ([raw trace](https://wrq.pve.local/api/jobs/560733a24c7a05f625de2d8274834e3cdc011f8d4f1f3ae5ece0943b893a9b5b/log/raw)) | 21254 | 112101 | 185 | 12 s | `560733a24c7a` |
| `model-admission-overtakes-deployed` | fails as headed (`inv_bounded_overtakes`) ([raw trace](https://wrq.pve.local/api/jobs/9c92f91dbdcdc41ec109c6178877ff6e7b2342d784e0a2738f23074b14ea5544/log/raw)) | 22088 | 119000 | 185 | 17 s | `9c92f91dbdcd` |
| `model-admission-overtakes-start` | witness `start_after_k_overtakes` reached in 181 steps ([raw trace](https://wrq.pve.local/api/jobs/deed84a0cd96d59f9bf0347f667fea85ca05d01af403ab65f66114a1b09154b6/log/raw)) | 22028 | 118570 | 183 | 11 s | `deed84a0cd96` |
| `model-admission-priority` | fails as headed (`eventually_starts`) ([raw trace](https://wrq.pve.local/api/jobs/98ada324151d46a90d77aa2af5dc59d588ff39c8945dfd4e569a68175c0706b8/log/raw)) | 20 | 40 | 8 | 8 s | `98ada324151d` |
| `model-admission-proven-head` | witness `proven_head` reached in 14 steps ([raw trace](https://wrq.pve.local/api/jobs/ec064c6ade19811030f3cf4a6f91e6150c5d26a7060e7da8c3bf7c4148fa7385/log/raw)) | 15 | 15 | 15 | 8 s | `ec064c6ade19` |
| `model-admission-ramp-confirmed` | passes | 236 | 260 | 32 | 8 s | `27f9aec014a9` |
| `model-admission-ramp-deployed` | fails as headed (`inv_bounded_head`) ([raw trace](https://wrq.pve.local/api/jobs/947a994e0d95775ed7510f300e949c32ac61de7af7da08df56c1fb40fa445b75/log/raw)) | 32 | 32 | 32 | 8 s | `947a994e0d95` |
| `model-admission-ramp-late-start` | witness `timed_start` reached in 31 steps ([raw trace](https://wrq.pve.local/api/jobs/b87ca58e375998a718ce114450e4b27cb47d7127dd85c6b9fd276b3373aa30a5/log/raw)) | 32 | 32 | 32 | 8 s | `b87ca58e3759` |
| `model-admission-ramp-pending` | passes | 32 | 33 | 32 | 8 s | `ad259125dee6` |
| `model-admission-ramp-start` | witness `timed_start` reached in 31 steps ([raw trace](https://wrq.pve.local/api/jobs/643ce6e54be96d12afead532b37c94c68fe112a26bd4c3c85ac9a306b67d8ddc/log/raw)) | 32 | 32 | 32 | 8 s | `643ce6e54be9` |
| `model-admission-service` | passes | 2361 | 5474 | 13 | 9 s | `e832ff3ac077` |
| `model-admission-service-late` | fails as headed (`inv_service_deadline`) ([raw trace](https://wrq.pve.local/api/jobs/28078090e0c9c0c6b29386554ae24accc680a334b1a63eb6bcc4862d74f17106/log/raw)) | 179 | 192 | 7 | 8 s | `28078090e0c9` |
| `model-admission-service-running` | fails as headed (`inv_running_listing`) ([raw trace](https://wrq.pve.local/api/jobs/6a745ec9119b5d8a159c454bef25d73583a93a8fa60b5134bb917aa03c0ac9cb/log/raw)) | 104 | 111 | 7 | 7 s | `6a745ec9119b` |
| `model-admission-start-confirmation` | passes | 15 | 16 | 15 | 8 s | `d1c33ede4ec2` |
| `model-admission-start-proof` | passes | 320 | 401 | 33 | 8 s | `e1c4fa6e0eff` |

<!-- models-results sha256: 6b1e4a0ab6035ee365175f940311c6b37912005609af7b5e4bdf2422d49ffec9 1fe9607555759a6c7ac042cb1f7ce5d9556995b6946fe457cab6ff32407be37c 83b05fc9e8bd7d125427632eb93fe4114a6e1566d2df35a8dae194a93d607a5d eaabc69ecee7259909ade3c57454cd3d290e25cad8b9b1e84c2f87d8267afb94 5f695ef4127afea020196b47cb7b5b4b88e6c43a649673210db6021e70b0f13f c113e4684cc55f3a0075baa0552d603f78df77d41cab29daba326418807ca27d b77931a09b8f9cada70e9ad4e7402eb4686d6e642d0d6b6f75e46229739206bb 6fa2e0e38100f7a336f6197bd86ae080c9d0633eb4afe801674299e853d2282e 0311c0b3a637aa4418cc5fea3eb3954803202cf1f375f2d53147258ab56a80d1 e28c04d7c7192503c7e206d06a27102e51c9072d64960cc6772592f5bc8b53ef 8cf892f741b5c5ca44a840e048a47d354dbbe98da120b69a1531d2bc73a450b5 634aee47b43270fd92085c7a6e760dee2335bf6fec918654d2247674be91bc0d e81ce0a4efb62bff1b3c15f19cc55aa3740623fceae6478be0c29e7802bc0cca 11f9b0f0b010315c4181faf4354df0109ce05f1bc3f6cdb138367627e5123ea0 9792fdc43afe91a36087dad77d4395e9812a6114483025d67734c37200e4a6eb bea775ad5abdc2604369231e4da7bb91a219215d879b2be15d7fc00605398a93 d5bb94decb22fb635fae2892c4123fc73c9e8ce253d3cee8b6a089c3876838c5 560733a24c7a05f625de2d8274834e3cdc011f8d4f1f3ae5ece0943b893a9b5b 9c92f91dbdcdc41ec109c6178877ff6e7b2342d784e0a2738f23074b14ea5544 deed84a0cd96d59f9bf0347f667fea85ca05d01af403ab65f66114a1b09154b6 98ada324151d46a90d77aa2af5dc59d588ff39c8945dfd4e569a68175c0706b8 ec064c6ade19811030f3cf4a6f91e6150c5d26a7060e7da8c3bf7c4148fa7385 27f9aec014a91bd9b09bfd314fae31486b1d48adeb14cabf0442bb6994a80758 947a994e0d95775ed7510f300e949c32ac61de7af7da08df56c1fb40fa445b75 b87ca58e375998a718ce114450e4b27cb47d7127dd85c6b9fd276b3373aa30a5 ad259125dee66dce03c0dcb6047b2df70dc8bacd79d2f36522e7443ccc0b06a0 643ce6e54be96d12afead532b37c94c68fe112a26bd4c3c85ac9a306b67d8ddc e832ff3ac07725a1839262adcd72164d3a5e4eeddcc3a1679a6dc0adc6cf7b1b 28078090e0c9c0c6b29386554ae24accc680a334b1a63eb6bcc4862d74f17106 6a745ec9119b5d8a159c454bef25d73583a93a8fa60b5134bb917aa03c0ac9cb d1c33ede4ec250a423d24bdca7fa6891f880212cb24c89641d23fa9af148ee24 e1c4fa6e0effa796cd7a2f0af3e8771dce80540bccdfb844494dbd2c4b70c627 -->
