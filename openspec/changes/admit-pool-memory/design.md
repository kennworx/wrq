## Decisions

The ledger accepts per-job counted memory in MiB. Counted memory is capped at the job's quota (its declared memory after the container memory cap), and a job without an observation counts at its quota. The input is transient, and is discarded when the job leaves the ledger.

A container job joining the tests pool counts the counted memory of every running and frozen job, its own included, plus the overrun margin. Running and frozen pool jobs count at their observations; every other running or frozen job (TLA, Quint, a container outside the pool) counts at its memory quota. The margin is the largest gap between a quota and its counted memory among the running and frozen pool jobs and the job being admitted. A frozen job keeps its memory and may run again, so it counts like a running one. A fit by counted memory is never stricter than the fit by quotas, because the largest gap is at most the sum of the gaps. Thaw needs no new check: the same jobs stay counted.

A TLA or Quint job, and a container job that does not join the pool, are checked as before: every running job at its quota.

The coordinator supplies counted memory to the local ledger before admission. Measured demand is the largest memory peak of the last `cpu_history_attempts` eligible attempts plus 10%, at most the quota; under `cpu_min_attempts` attempts it is the quota. A running pool job counts the greater of that and the highest aggregate memory reading in `cpu_live_window_secs`, at most its quota. Key identity, eligibility and the fallback when the metric store cannot be read are those of CPU. The history settings keep their `cpu_` names; the 10% is a constant. Multi-host wiring waits for a second host, like CPU.

A waiting pool job that does not fit says so as `memory (41 GiB counted plus 30 GiB overrun margin, 70 GiB free)`. Its waiting numbers carry the declared memory and the margin; `needs_memory_mib` is the counted memory and `free_memory_mib` the usable memory less what the running jobs count, so the job fits when its counted memory plus the margin is at most the free memory.

A job's memory peak in its run figures is the sum of its containers' own peaks, at least the sampled aggregate. Figures kept before that carry no `memory_summed` mark (serde default false); memory admission ignores them and counts the quota until the minimum number of marked figures is among the attempts read, while CPU history keeps using them. Nothing is rewritten or deleted.
