# admission results

[Model, properties and how to rerun](README.md). Depth is TLC's search depth;
witness steps count transitions from the initial state. Time is the queue's
recorded run time in seconds. See [the queue results](#queue-results) for
recorded job IDs and raw traces. The two compressed TLC traces omit the
host-specific kernel suffix.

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

[`load_elapsed_ms`]: https://github.com/martynovs/wrq/blob/0568ec9cf2c2f9fbc810e662f0ea55745b233c98/crates/wrq-core/src/ledger.rs#L3702-L3710
[`start_not_in_load`]: https://github.com/martynovs/wrq/blob/0568ec9cf2c2f9fbc810e662f0ea55745b233c98/crates/wrq-core/src/ledger.rs#L3638-L3647

## Bounded overtaking

### Deployed counterexample (first run)

[Original TLC trace](traces/pre-1713-overtakes.tlc.gz), from queue job
`31ca5f014df643ad861ac3bd25dcd6ef0f05a3ac6b4642a0fcf52cb0f9d8e647`:
`inv_bounded_overtakes` fails on the deployed !1638 rules (22,088 distinct
states, 118,994 generated, search depth 185). The head is ready, eligible only
for tests, and needs 8 host CPUs; steady readings leave room for a 4-CPU arrival.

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
are synthetic (P=1, B=2); the trace does not explain what caused the observed
pause or predict its duration.

| State | Time | Runner, manager and published view |
| ---: | ---: | --- |
| 1 | 0 | Incumbent runs and holds the whole slot. Waiter is image-ready. |
| 2 | 0 | Incumbent exits at the runner; the manager has not settled it. |
| 3–4 | 1–2 | Nominal scans can be missed. Both the live ledger and the list still show the incumbent as Running. |
| 5 | 3 | Published list still shows Running, past B from exit. `inv_running_listing` fails. |
| 6 (deadline run) | 4 | No grant, past P+B from the physical release. `inv_service_deadline` fails. |

The list case models the gap **before** durable settlement. The deadline case
models a stalled service pass, not time from admission to launch. See the
[Rust action mapping](README.md#rust-action-mapping) for the counterparts. A
queued directed run (job `a8e946fc07a2`)
adds both outcomes of `admit_ready`: at time 3 the live
ledger still holds the slot, so a scan refuses; after settlement at time 4 a
scan grants. In a second trace the manager settles at time 1, then stalls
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
layout, not that Docker applied it or that the host had that layout.
The separate measurement of 191% of one CPU for the manager over 30 s
is not a parameter or a result of this model.

## Queue results

Regenerate with `just models-results admission`. The trace links below use
`wrq.example.test` in place of the manager that recorded the jobs.

| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |
| --- | --- | --- | --- | --- | --- | --- |
| `model-admission` | passes | 3912 | 36515 | 18 | 12 s | `10271e58295a` |
| `model-admission-alternate-memory` | passes | 9 | 12 | 6 | 8 s | `0219d60db0c8` |
| `model-admission-cpu-growth` | fails as headed (`inv_lent_kind_after_growth`) ([raw trace](https://wrq.example.test/api/v1/jobs/e339a56a6bc5076ce6151fd4c30032c379c32fa8a0d7f14c8670fa5eebb00536/log/raw)) | 1387 | 8343 | 7 | 8 s | `e339a56a6bc5` |
| `model-admission-cpu-ids` | passes | 10066 | 108272 | 19 | 8 s | `bd965be68da3` |
| `model-admission-deployed` | fails as headed (`head_starts`) ([raw trace](https://wrq.example.test/api/v1/jobs/ab26928e4dd0725fc90e3fe96b77fd181ce1c3ccb7dfc38c7355fa5f6c6a03d4/log/raw)) | 4324 | 34426 | 12 | 11 s | `ab26928e4dd0` |
| `model-admission-four-lent-ids` | passes | 8 | 12 | 4 | 8 s | `463387dab4ba` |
| `model-admission-idle-deployed` | fails as headed (`inv_non_delaying_start`) ([raw trace](https://wrq.example.test/api/v1/jobs/e80f4c84a8dd2d781b72744283589b95c715a948161515a2be914cbd5c2a2a49/log/raw)) | 12 | 14 | 6 | 8 s | `e80f4c84a8dd` |
| `model-admission-idle-fixed` | passes | 20 | 30 | 5 | 8 s | `2a4ed1ee50bd` |
| `model-admission-idle-gate` | passes | 10 | 14 | 5 | 8 s | `28f5066c4c10` |
| `model-admission-memory` | passes | 960 | 8444 | 11 | 10 s | `6650b3ec25ed` |
| `model-admission-memory-deployed` | fails as headed (`starts_or_explained`) ([raw trace](https://wrq.example.test/api/v1/jobs/45bcf46cd88a4369340d21d1a992605c3b808599a755704c0573fa88e2663216/log/raw)) | 8 | 11 | 5 | 8 s | `45bcf46cd88a` |
| `model-admission-memory-exclusive-start` | witness `exclusive_start` reached in 2 steps ([raw trace](https://wrq.example.test/api/v1/jobs/414b44ca04f6d69eeebe46839af5947e683920152582f82d01a9e213e3539a9c/log/raw)) | 61 | 123 | 3 | 8 s | `414b44ca04f6` |
| `model-admission-memory-host-wait` | witness `memory_wait` reached in 5 steps ([raw trace](https://wrq.example.test/api/v1/jobs/bd3ba2b198b441d73d1b01549405fbc197dd4f6cd61e52c17a59da146015fb35/log/raw)) | 243 | 1399 | 6 | 9 s | `bd3ba2b198b4` |
| `model-admission-memory-pool-start` | witness `pool_start` reached in 2 steps ([raw trace](https://wrq.example.test/api/v1/jobs/05e8148e4936c432a2cbef5af56939fb4947eec991f0780b8fcaa8a6215216e8/log/raw)) | 6 | 7 | 4 | 8 s | `05e8148e4936` |
| `model-admission-overtakes-age-first` | passes | 21254 | 112113 | 185 | 10 s | `8528f728ea6d` |
| `model-admission-overtakes-age-first-start` | witness `start_ahead_of_priority` reached in 183 steps ([raw trace](https://wrq.example.test/api/v1/jobs/6f9444db0ae49f8e1511f531e3d5661b5bdbf5007f089640c3e7fd06bd26cf77/log/raw)) | 21254 | 112101 | 185 | 11 s | `6f9444db0ae4` |
| `model-admission-overtakes-deployed` | fails as headed (`inv_bounded_overtakes`) ([raw trace](https://wrq.example.test/api/v1/jobs/db94cf1ac3255b73ed078e762a94e6c593ea55eea861a901b1baf3f4be641204/log/raw)) | 22091 | 119028 | 185 | 11 s | `db94cf1ac325` |
| `model-admission-overtakes-start` | witness `start_after_k_overtakes` reached in 181 steps ([raw trace](https://wrq.example.test/api/v1/jobs/064d4ea3405b052b935224609712643abeb4d67858c1d12322c809f74678f0d7/log/raw)) | 22026 | 118570 | 183 | 22 s | `064d4ea3405b` |
| `model-admission-priority` | fails as headed (`eventually_starts`) ([raw trace](https://wrq.example.test/api/v1/jobs/78188752cb1657d535290b2891eeec0577eec008f69755aafbf8584040922ada/log/raw)) | 20 | 40 | 8 | 8 s | `78188752cb16` |
| `model-admission-proven-head` | witness `proven_head` reached in 14 steps ([raw trace](https://wrq.example.test/api/v1/jobs/88e8345ecb2a08ee55b8b409ca7a0673a605a2ddc11575a840a46bf05443ba60/log/raw)) | 15 | 15 | 15 | 7 s | `88e8345ecb2a` |
| `model-admission-ramp-confirmed` | passes | 236 | 260 | 32 | 8 s | `6b60a1ba3ddb` |
| `model-admission-ramp-deployed` | fails as headed (`inv_bounded_head`) ([raw trace](https://wrq.example.test/api/v1/jobs/cf6a61d47995591f19be7dea379c54c90e5727431d722097628093c0d706708b/log/raw)) | 32 | 32 | 32 | 7 s | `cf6a61d47995` |
| `model-admission-ramp-late-start` | witness `timed_start` reached in 31 steps ([raw trace](https://wrq.example.test/api/v1/jobs/385492cbcc8d45acf0c0bc7fc47d4fbf4f06a543395cc9c7586c52b916f664fa/log/raw)) | 32 | 32 | 32 | 8 s | `385492cbcc8d` |
| `model-admission-ramp-pending` | passes | 32 | 33 | 32 | 8 s | `7342574c82fd` |
| `model-admission-ramp-start` | witness `timed_start` reached in 31 steps ([raw trace](https://wrq.example.test/api/v1/jobs/0153f4df35de0be30a979d8ee2d65c215a414a948642003c75a08b36af44f350/log/raw)) | 32 | 32 | 32 | 8 s | `0153f4df35de` |
| `model-admission-service` | passes | 2361 | 5474 | 13 | 7 s | `42ff370304ef` |
| `model-admission-service-late` | fails as headed (`inv_service_deadline`) ([raw trace](https://wrq.example.test/api/v1/jobs/e9468a060f21f1d56f9b019698b93fcd9e7825814e75bfdbbc01796c428dd538/log/raw)) | 295 | 327 | 8 | 7 s | `e9468a060f21` |
| `model-admission-service-running` | fails as headed (`inv_running_listing`) ([raw trace](https://wrq.example.test/api/v1/jobs/991196f1ceda66cf407cf7fab18d936b434408bc742a40d7e5f4765ce33384ca/log/raw)) | 108 | 115 | 7 | 7 s | `991196f1ceda` |
| `model-admission-start-confirmation` | passes | 15 | 16 | 15 | 7 s | `580d3ea3e58b` |
| `model-admission-start-proof` | passes | 320 | 401 | 33 | 7 s | `83faa832454d` |

<!-- models-results sha256: 6f9e72dfa03446714a2ea7ba6df1b9b84f50b7546e20e4853a2dd8f5c0388161 164f6772d99ba07bc01af200fb4cb092eb28e951f016e2a43e97d90f419f77b3 10271e58295aa5a636382b52fb44f1afc76d84ceb2c1e3794c3882d3f60f43e2 0219d60db0c8db7ecbfc841a2bd555e7bc2312f6b699943d7f1ee7a027bcf634 e339a56a6bc5076ce6151fd4c30032c379c32fa8a0d7f14c8670fa5eebb00536 bd965be68da3b851ba9e15372bd21406153350c2193249d6e1b359e16856ce8d ab26928e4dd0725fc90e3fe96b77fd181ce1c3ccb7dfc38c7355fa5f6c6a03d4 463387dab4ba20a01a7e559f3fcf6783c65ec445280816e82fafcbc565420b13 e80f4c84a8dd2d781b72744283589b95c715a948161515a2be914cbd5c2a2a49 2a4ed1ee50bd32423b0b200285c2dbfb40ec40aba4c6f78f065a85ae4fab9086 28f5066c4c10eed8e9a85d22cd2fc614fa3c7a570aaa7219f51d71d6444e5992 6650b3ec25ed3e9ee2ae2875194e924b6ef7c5765e7b918c475ba1ee3a68a719 45bcf46cd88a4369340d21d1a992605c3b808599a755704c0573fa88e2663216 414b44ca04f6d69eeebe46839af5947e683920152582f82d01a9e213e3539a9c bd3ba2b198b441d73d1b01549405fbc197dd4f6cd61e52c17a59da146015fb35 05e8148e4936c432a2cbef5af56939fb4947eec991f0780b8fcaa8a6215216e8 8528f728ea6d40e9a06f29cc0338b362d7756ba62d0cbdd2ca2251f1b0ee535a 6f9444db0ae49f8e1511f531e3d5661b5bdbf5007f089640c3e7fd06bd26cf77 db94cf1ac3255b73ed078e762a94e6c593ea55eea861a901b1baf3f4be641204 064d4ea3405b052b935224609712643abeb4d67858c1d12322c809f74678f0d7 78188752cb1657d535290b2891eeec0577eec008f69755aafbf8584040922ada 88e8345ecb2a08ee55b8b409ca7a0673a605a2ddc11575a840a46bf05443ba60 6b60a1ba3ddbb3a4c3b84b008908534979a40123c45a7d253d920b9ef1c231d2 cf6a61d47995591f19be7dea379c54c90e5727431d722097628093c0d706708b 385492cbcc8d45acf0c0bc7fc47d4fbf4f06a543395cc9c7586c52b916f664fa 7342574c82fdf15b8ad8ebdb728f114a040fbf0fe6678cbb8d596293e38d9e31 0153f4df35de0be30a979d8ee2d65c215a414a948642003c75a08b36af44f350 42ff370304efbd0a857cab2779845f7ae113cc744201c6bdeec894ef11c67ce4 e9468a060f21f1d56f9b019698b93fcd9e7825814e75bfdbbc01796c428dd538 991196f1ceda66cf407cf7fab18d936b434408bc742a40d7e5f4765ce33384ca 580d3ea3e58b8d86f2fe521644fcc6e15103c7e10477a417b1f6918cdc9a0225 83faa832454ddba0f49338f8c5b8a5e5aca7940d1c07ccd859f7792b5d02deed -->
