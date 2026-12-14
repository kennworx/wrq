## ADDED Requirements

### Requirement: The page shows the tests pool as one block

The Hosts page SHALL show the tests pool as one block with its declared CPUs, size and overbooked CPUs, with a row for each job in it giving its quota. It SHALL NOT render a row for each CPU in the pool. A running or ended pool job SHALL show `pool, limit N CPUs` (`pool, limit 1 CPU` for one CPU) instead of CPU ids, without consulting a mode. A job waiting for the pool SHALL show the ledger's reason.

#### Scenario: Inspect a busy pool

- **WHEN** the tests pool of 16 CPUs holds a 4-CPU and an 8-CPU job
- **THEN** the page shows "12 of 16 CPUs declared · 0 overbooked" and a row for each job, and the TLA-affined CPUs keep their rows

#### Scenario: A running pool job without a mode

- **WHEN** an 8-CPU job runs in a 16-CPU pool and the response omits `pool_mode`
- **THEN** its Running row shows "pool, limit 8 CPUs" and no CPU ids
