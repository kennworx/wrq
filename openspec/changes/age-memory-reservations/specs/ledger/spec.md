## MODIFIED Requirements

### Requirement: A smaller job may skip a blocked bigger one

A job that cannot start SHALL NOT stop a job behind it in its class that asks for strictly fewer CPUs, except for an active aging memory reservation. A job that asks for as many CPUs or more SHALL NOT start while a job ahead of it in its class is blocked. A class is the side of the host a kind is home on.

#### Scenario: A small TLA job passes a blocked big one

- **WHEN** a big TLA job without a reservation is blocked and a small one waits behind it with CPUs free
- **THEN** the small one starts

#### Scenario: A bigger job does not pass a smaller blocked one

- **WHEN** a 1-CPU job is blocked on memory and a 2-CPU job behind it would fit
- **THEN** the 2-CPU job waits

## ADDED Requirements

### Requirement: An aged memory-only blocker may reserve admission

A host with `[admission]` SHALL activate an aging reservation once per queue entry if it has waited longer than `reserve_after` (default 30 minutes) and waits only for memory. While active, the reservation SHALL stop later arrivals in the same class and later arrivals with strictly fewer CPUs in another class whose admission would take memory it needs. The reservation SHALL end when the job is admitted or `reserve_max` (default two hours) after activation. An expired reservation SHALL NOT renew for that entry on that host. Running jobs SHALL NOT be interrupted. A host without `[admission]` SHALL keep ordinary skip-ahead.

#### Scenario: Skip-ahead waits for an aged job

- **WHEN** an eligible job that needs 70 GiB has waited 31 minutes and can get its CPUs but only 52 GiB are free
- **THEN** a later job needing 8 GiB in the same class waits with `held for <job>: needs 70 GiB, 52 free`
- **AND** it is considered normally once the reserving job starts or the reservation expires

#### Scenario: A job gets CPUs late

- **WHEN** a job first becomes blocked only by memory more than two hours after it joined the queue
- **THEN** it can activate a new reservation if it has not reserved before on that host
