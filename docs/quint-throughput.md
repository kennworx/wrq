# Why Quint jobs check fewer states per second

The measurement behind, taken on pve on
2026-11-19. The owner asked why Quint models take far longer than hand-written TLA. In ruex
the hand-written `ViewChange` reached 1.15 M distinct states/s. The Quint `view-change` reached
about 13 K/s, about 85 times slower. This page splits that gap into its factors. The engine and
the encoding were measured on one small model. The worker count was measured from 1 to 4 workers
only, so its share of the gap is a bound, not a measurement. This is a
historical comparison, separate from the [latest queue results for models in
`models/`](../models/README.md#reading-a-results-table).

## The controlled model

[`quint-throughput/`](quint-throughput/) holds a view-change-shaped model written twice: Quint
([`replica.qnt`](quint-throughput/replica.qnt): records, variants, maps, lists, folds) and
hand-written TLA+ ([`Replica.tla`](quint-throughput/Replica.tla): records with a `type` field,
functions, sequences). Both reach **2,006,526 distinct states, 6,305,857 generated, depth 20**.
Equal counts at every measure are strong evidence of one state graph, so the encoding is what differs.

Runs used the `localhost/wrq-quint:9` image (TLC 2026.09.25, Java 25, tlx `e80ee4f`, the pinned
Quint fork `8a5a1aa`). Each ran in one container labelled `wrq.measure=372`, on 4 pinned CPU ids, with
15 GiB and a TLC heap of 70 % of that, as wrq gives a `small` job. Runs went one at a time.
[`emit.sh`](quint-throughput/emit.sh) emits a model as wrq's preparation does. [`run.sh`](quint-throughput/run.sh)
and [`run-tlx.sh`](quint-throughput/run-tlx.sh) start TLC and tlx with wrq's arguments. Each run
records wall time and its container's CPU time (cgroup `cpu.stat`). The scripts expect the files
under `/m` inside that image.

**These numbers were taken outside wrq.** The container was started by hand and read with
`docker exec`, before the owner's order of 2026-11-19 that nothing runs on pve outside wrq.
Treat them as indicative until they are repeated as `small` wrq jobs. Do not run the scripts
by hand on pve. TLC options beyond `-deadlock` and worker counts other than a size's CPUs
cannot go through `wrq submit`.

Three variants of `replica.qnt` change one thing each, and keep the same states. Make each with
`patch -o replica_<name>.qnt replica.qnt replica_<name>.diff`:
- [`replica_bound.diff`](quint-throughput/replica_bound.diff): the bounds `nent < MAX_ENT` and
  `nlost < MAX_LOST` move from the actions into `val StateBound`, passed as `--constraint StateBound`;
- [`replica_nofold.diff`](quint-throughput/replica_nofold.diff): the folds become `filter`,
  `forall` and `chooseSome`;
- `replica_rec.diff`, not kept here for its size and posted on
: the sum types `Status`
  and `Msg` become strings and one record type `{ kind: str, … }`, and `receive` becomes an `any`
  over guarded arms instead of a `match`.
[`replica_View.tla`](quint-throughput/replica_View.tla) adds a `VIEW` to the emitted module.

## The answer

Three factors separate the two runs. The hand-written `ViewChange` ran on tlx with about 16
workers. The Quint `view-change` ran on TLC with 4 workers, inside TLA that Quint emits:

| Factor | Measured | Where it can change |
| --- | ---: | --- |
| Engine: tlx against TLC, hand-written TLA | 11× (wall time: 2.1 s against 21.9–24.5 s) | Quint's tlx path (below) |
| Worker count: 16 against 4 | at most 4× (TLC banner: `4 workers on 12 cores`); 1 → 4 workers gave 2.0–2.3× on TLC and 2.1× on tlx | wrq: the first attempt's size |
| Encoding: emitted Quint against hand-written, both on TLC | 2.3× (1 worker: 117 s against 50 s) | the pinned Quint fork |

The product is at most about 100× (11 × 4 × 2.3). If 4 → 16 workers scaled as 1 → 4 did here, it
would be 50–60×. The observed gap is 74× in distinct states per second (1.15 M/s against 15.6 K/s,
attempt 5 of `view-change`), and that rate also depends on the shape of each state space. No run
used 16 workers, so the measurements bound the gap; they do not account for it exactly.

Quint cannot simply use tlx. On the emitted Quint, tlx runs below TLC: it lowers the folds
(`ApaFoldSet`) to its interpreter, so per CPU-second it checks 12 times fewer states than TLC and
300 times fewer than tlx on the hand-written TLA.

## 1. Workers and CPUs

Read from the runner's API and logs on 2026-11-19; nothing was changed.

| Job | Engine | CPUs pinned | Engine banner | Generated/s | Per worker | Distinct/s | Per worker |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: |
| Quint `view-change` 5b0d91d5, attempt 5 (09:25–11:24) | TLC | 4–15 (12) | 4 workers on 12 cores, 44,601 MB heap, `MSBDiskFPSet`, `DiskStateQueue` | 131 K | 32.8 K | 15.6 K | 3.9 K |
| Quint `keeper-drop` 1faca9d7, after its resume (85 s) | tlx | 4–15 (12) | 12 workers on 12 cores, 71,680 MB fingerprint memory | 75 K | 6.3 K | 25.5 K | 2.1 K |
| Hand-written `ViewChange`, run by tlcq on the VM | tlx | tlcq's slot E (16–31) | about 16 workers (tlcq's spec, from the ruex side; the run recorded none) | not recorded | not recorded | 1.15 M | 72 K |

In `view-change`'s late levels TLC generated 8.2 states per new distinct one. Compare generated states
per second per worker, as the tables below do.

## 2. The emitted TLA

[`emit.sh`](quint-throughput/emit.sh) produces `replica.tla` (10.7 KB) beside `Apalache.tla` and
`Variants.tla`. The emitted file has the same four variables as the hand-written one: no extra or
nondeterministic variable. What differs:

- A variant is a one-key function, `Variant(tag, v) == [t \in {tag} |-> v]`. `VariantTag` is a
  `CHOOSE` over its domain, and every `match` becomes a `CASE` over `LET` lambdas.
- A fold is `ApaFoldSet`: a `RECURSIVE` operator that `CHOOSE`s an element and subtracts it from the
  set at each step.
- `l.indices` rebuilds a set on each use, `IF DOMAIN l = {} THEN {} ELSE (DOMAIN l \cup {0}) \ {Len(l)}`.
  Every index is then shifted by one.
- tlx's layout (its own statistic of state size): 222 words hand-written, 558 emitted (variants as
  functions). TLC reports no state size.

## 3. Engines, workers and options on the same model

Generated states per second per worker; 6,305,857 states generated unless noted. Where two runs
exist, both are given. TLC's state space was the same in every run except the `VIEW` and the
constraint.

| Run | Wall | CPU | Generated/s per worker |
| --- | ---: | ---: | ---: |
| TLC, hand-written, 1 / 2 / 4 workers | 50.1 / 27.4 / 21.9–24.5 s | 57 / 62 / 84–95 s | 126 K / 115 K / 64–72 K |
| TLC, emitted Quint, 1 / 2 / 4 workers | 117.5 / 64.1–76.7 / 51.7–60.8 s | 129 / 137–165 / 202–207 s | 54 K / 41–49 K / 26–30 K |
| tlx, hand-written, 1 / 4 workers | 4.3 / 2.1 s (search alone 4.2 / 1.9 s) | 5.4 / 7.8 s | 1.49 M / 812 K (search time) |
| tlx, emitted Quint, 4 workers | stopped at 300 s, 2,972,234 generated | 1,195 s | 2.5 K |
| TLC, emitted, `-fpbits 1` | 49.7–57.1 s | 193–221 s | as 4 workers |
| TLC, emitted, `-fp 1` | 50.5–60.1 s | 198–208 s | as 4 workers |
| TLC, emitted, `OffHeapDiskFPSet` | 50.2–58.0 s | 195–224 s | as 4 workers |
| TLC, emitted, `VIEW` without the history counter `nlost` | 49.6–65.3 s, 1,806,635 distinct (−10 %) | 180–197 s | as 4 workers |
| TLC, emitted, bounds as `--constraint` instead of guards | 80.6–128.9 s, 27,485,086 generated (4.4×) | 318–376 s | — |
| TLC, emitted, folds replaced by `filter`/`forall` | 53.6 s | 155 s | as 4 workers |
| TLC, emitted, variants replaced by one record type | 63.2 s | 180 s | as 4 workers |
| tlx, emitted, folds replaced by `filter`/`forall` | 41.0 s (9 interpreter nodes, was 180) | 163 s | 38 K |
| tlx, emitted, variants replaced by one record type | stopped at 300 s, 3,491,912 generated (180 interpreter nodes) | 1,185 s | 2.9 K |

Symmetry was not measured. TLC applies `SYMMETRY` only to sets of model values. Quint emits
integers and strings, and its `.cfg` has no `SYMMETRY` line, so a Quint model cannot ask for it.
The model's nodes are not symmetric either: the primary is `view % 3`.

The ruex models show the same tlx fallback at scale. every tlx attempt of catch-up-source
reported `7/7 actions lowered, 0 fully typed; IR nodes 5026 (1171 boxed, 484 interpreter)` (one 5005), and
keeper-drop `16/16 actions lowered, 0 fully typed; IR nodes 597479 (71348 boxed, 4970 interpreter)`.
The tlx logs of view-change, settlement, log-manager, management-log, book-matching and
shipping end at `compile: pre-run`, still lowering. Those attempts were killed for memory
(view-change, settlement; book-matching at big) or ended at their time cap with no checkpoint (log-manager,
management-log, shipping; book-matching at medium). shipping and keeper-drop also had pre-runs that failed (`Attempted to access index 1 of tuple`, `Attempted to apply Head to
the empty sequence`).

## Recommendation per factor

| Factor | Recommendation | Side |
| --- | --- | --- |
| Worker count | TLC recovers a checkpoint only with the workers that wrote it (glossary, **Workers**), so `view-change` stayed at 4 workers on 12 CPUs after its first small attempt. (closed) made a resumed TLC job hold its checkpoint's CPUs, refuse a size with others, and show "workers N of M CPUs", because TLC refuses more workers on `-recover` and miscounts with fewer. It does not size the first attempt. What remains: give a TLC job's first attempt the size it will need, or start over instead of recovering when the size grows. | wrq |
| Engine | Make tlx lower `ApaFoldSet` natively, or have the fork emit folds tlx can lower. Removing folds moved tlx from 2.5 K to 38 K per worker. Until then, tlx on a Quint model whose compile line reports interpreter nodes is slower than TLC. | pinned tlx or Quint fork; wrq picks the pins |
| Folds in the models | Write `filter`, `exists` and `forall` in place of `fold` where the model allows: tlx gains 15×, TLC is unchanged. | ruex models |
| Encoding on TLC (2.3×) | Neither folds nor variants explain it (both variants measured). The remaining candidates are the `indices` rewrite and the `LET` lambdas, each unmeasured. | Quint fork |
| Bounds | Keep bounds as guards in the actions, not as a `StateBound` constraint: a constraint generated 4.4× the states and took 1.3–2.5× the time (80.6–128.9 s against 51.7–60.8 s). | ruex models |
| `VIEW` | 10 % fewer states here, at a soundness cost (it merges states that differ in history); Quint cannot emit one. Not worth a change. | — |
| `-fpbits`, `-fp`, off-heap fingerprint set | No effect beyond run-to-run noise. No change. | — |
| Symmetry | Needs model values, which Quint cannot emit. Only a fork change could offer it. | Quint fork |
