## ADDED Requirements

### Requirement: Status shows a pool job's CPU allocation

`wrq status` and `wrq ls` SHALL show `pool limit N CPUs` (`pool limit 1 CPU` for one CPU) using the admitted CPU count whenever `pool_size` is present. The client SHALL tolerate an absent or legacy `pool_mode` without consulting it. Jobs pinned to CPU ids have nothing added.

#### Scenario: A pool job without a mode

- **WHEN** an 8-CPU job is admitted to a 16-CPU pool and the response omits `pool_mode`
- **THEN** its status line shows `pool limit 8 CPUs` without the pool's size
