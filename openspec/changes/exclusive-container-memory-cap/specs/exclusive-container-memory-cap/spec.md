## ADDED Requirements

### Requirement: Container memory caps follow CPU grants

A container job admitted on exclusive CPU ids SHALL use the optional top-level host setting `exclusive_container_memory_cap_mib` as its memory cap, falling back to `container.memory_cap` if absent. The setting SHALL be a positive integer in MiB. A job admitted to the tests pool or lent pool SHALL use `container.memory_cap`. The applicable cap SHALL clamp the declared memory, not increase it. An exclusive grant SHALL still fit the ledger's usable memory and SHALL NOT preempt a model job. Once admitted, the job SHALL retain its quota across reloads. Status and the page SHALL name the applicable cap when it clamps the job.

#### Scenario: A container job on exclusive borrowed CPUs

- **WHEN** a job declares 96 GiB, the exclusive cap is 64 GiB, and it can borrow exclusive CPUs
- **THEN** it waits until 64 GiB is free and runs with a 64 GiB quota
- **AND** status and the page show `declared 96 GiB, capped to 64 GiB (exclusive-CPU cap)`

#### Scenario: A container job in a pool

- **WHEN** the same job is admitted to the tests pool or lent pool and `container.memory_cap` is 8 GiB
- **THEN** it runs with an 8 GiB quota
- **AND** status and the page name the container cap

#### Scenario: No exclusive cap set

- **WHEN** `exclusive_container_memory_cap_mib` is absent
- **THEN** a container job on exclusive CPUs uses the same cap as a container job in a pool
