# ledger Specification

## Purpose
The ledger keeps the queue of one host and decides which waiting job is admitted, which CPU ids it
is pinned to, and whether its memory fits. It applies priority, first in first out, skip-ahead, and
home CPUs and lending so jobs share the host without sharing CPU ids or exceeding usable memory.
## Requirements
### Requirement: A job declares what it needs

A container job SHALL declare CPUs and memory, both above zero; a TLA or Quint job SHALL declare a
size. A job missing one SHALL be rejected with an error naming the field. A job whose id is already
queued or running SHALL be rejected. A job that could never fit the host SHALL be rejected: one that
asks for more CPUs than its side holds plus what it may borrow, or more memory than is usable.

#### Scenario: A missing field is named

- **WHEN** a container job is submitted without `memory`
- **THEN** it is rejected with an error that names `memory`

#### Scenario: A job that can never run is refused

- **WHEN** a container job asks for 17 CPUs on a host with 16 CPUs in its two lists
- **THEN** it is rejected

### Requirement: Every job is pinned to its own CPUs

An admitted job SHALL hold concrete CPU ids from the config's lists, and no CPU SHALL be held by two
jobs. Contiguous ids SHALL be preferred.

#### Scenario: A contiguous run is chosen

- **WHEN** ids 0 to 1 and 4 to 7 are free and a 4-CPU job is admitted
- **THEN** it holds 4, 5, 6 and 7

### Requirement: Memory fits

A job SHALL be admitted only if its memory plus the memory of the running jobs is at most the usable
memory. A TLA job's memory is its size's memory unless an explicit resume overrides it; the override
SHALL be positive, fit the host and be counted in the admission without changing home CPU policy.

#### Scenario: Memory blocks a job with free CPUs

- **WHEN** a running job holds 12 of 20 GiB usable and a job asks for 12 GiB with CPUs free
- **THEN** it waits until the first ends

### Requirement: Order is priority, then first in first out

Ordinary waiting jobs SHALL be considered by priority, highest first, and equal priorities in
submission order. A job's priority defaults by kind, with container jobs above TLA and Quint jobs,
and may be set per job. Explicit TLA checkpoint resumes SHALL enter first in the queue, without
interrupting admitted jobs or bypassing CPU, memory and lending constraints.

#### Scenario: Priority and then arrival

- **WHEN** three ordinary jobs of priorities 1, 9 and 5 wait for the same CPUs, and two more of equal priority arrive in turn
- **THEN** they are admitted in priority order, and the equal ones in arrival order

### Requirement: A smaller job may skip a blocked bigger one

A job that cannot start SHALL NOT stop a job behind it in its class that asks for strictly fewer
CPUs. A job that asks for as many CPUs or more SHALL NOT start while a job ahead of it in its class is
blocked. A class is the side of the host a kind is home on.

#### Scenario: A small TLA job passes a blocked big one

- **WHEN** a big TLA job is blocked and a small one waits behind it with CPUs free
- **THEN** the small one starts

#### Scenario: A bigger job does not pass a smaller blocked one

- **WHEN** a 1-CPU job is blocked on memory and a 2-CPU job behind it would fit
- **THEN** the 2-CPU job waits

### Requirement: Home CPUs and lending

Each side's listed CPUs are its home. A container job SHALL use general CPUs or the tests pool first.
When the host enables container lending and the general set or pool cannot admit it, the job MAY
borrow idle TLA CPUs exclusively, up to the host's aggregate cap, only while no TLA or Quint job is
queued. Held jobs and jobs waiting for memory count as queued. A pool borrower is not a pool member;
existing pool shares and cpusets do not change. When borrowing, a container job SHALL prefer one
contiguous range when it fits within the cap, even if it borrows more TLA CPUs than the minimum;
otherwise it takes available home CPUs first. A TLA or Quint job whose missing CPUs are held by
container borrowers SHALL identify them when their return would let the job start. A TLA or Quint
job SHALL take home CPUs first and may borrow idle general CPUs as its size's `may_borrow` says, only without a tests pool and while the
general side has no job waiting that could use them. A running job SHALL never be interrupted, and a
borrowed CPU is home again when its borrower ends.

#### Scenario: Idle TLA CPUs are not lent to containers

- **WHEN** container lending is off, the general CPUs are occupied and a container job waits while TLA CPUs are idle
- **THEN** the container job waits for general CPUs

#### Scenario: Pool overflow borrows TLA CPUs

- **WHEN** a container job cannot join the tests pool, lending is enabled, no TLA or Quint job is queued and enough idle TLA CPUs remain within the cap
- **THEN** it is admitted exclusively on those TLA CPUs without changing pool jobs

#### Scenario: Waiting model work prevents a loan

- **WHEN** a TLA or Quint job is queued, including on hold or waiting for memory
- **THEN** no new container job borrows TLA CPUs

#### Scenario: A big job never borrows

- **WHEN** a big TLA job waits for TLA CPUs while the general CPUs are idle and no test waits
- **THEN** it waits for its own side

### Requirement: A reload applies to jobs admitted afterwards

Replacing the host config SHALL NOT change what a running job holds. A waiting TLA or Quint job SHALL
be admitted with the sizes of the config in force when it is admitted.

#### Scenario: A new size applies to a waiting job

- **WHEN** a job waits and a reload makes its size 2 CPUs
- **THEN** it is admitted with 2 CPUs

### Requirement: Reclaim deadline

When a service pass selects a reclaim for fresh admission or thaw on a host, the coordinator SHALL start a 60-second reporting deadline before checking whether the borrowers have settled their starts or confirmed their moves. Retries for the same continuously selected model on that host SHALL NOT restart the clock.

#### Scenario: Confirmation is missing at the deadline

- **WHEN** a selected reclaim is still unconfirmed in a service pass at or after its deadline
- **THEN** the waiting reason names the expired deadline, host, CPU IDs and planned borrowers, and the coordinator logs the escalation once for that wait
- **AND** the model remains queued or frozen rather than using potentially occupied IDs
- **AND** safe retries and normal per-host placement continue without bypassing the CPU and load checks

#### Scenario: The host confirms the reclaim

- **WHEN** the selected host confirms the current reclaim
- **THEN** the coordinator clears the reclaim warning and proceeds with admission or thaw if still eligible, even if the reclaim had exceeded the reporting deadline
