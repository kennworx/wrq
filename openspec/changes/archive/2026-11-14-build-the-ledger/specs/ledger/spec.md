## ADDED Requirements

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
memory. A TLA job's memory is its size's memory.

#### Scenario: Memory blocks a job with free CPUs

- **WHEN** a running job holds 12 of 20 GiB usable and a job asks for 12 GiB with CPUs free
- **THEN** it waits until the first ends

### Requirement: Order is priority, then first in first out

Waiting jobs SHALL be considered by priority, highest first, and equal priorities in submission order.
A job's priority defaults by kind, with container jobs above TLA and Quint jobs, and may be set per job.

#### Scenario: Priority and then arrival

- **WHEN** three jobs of priorities 1, 9 and 5 wait for the same CPUs, and two more of equal priority arrive in turn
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

Each side's listed CPUs are its home. A job SHALL take home CPUs first, and SHALL borrow the other
side's idle CPUs only for the rest, only while the other side has no job waiting, and only if the job
may borrow. A container job may borrow; a TLA or Quint job may as its size's `may_borrow` says. A
running job SHALL never be interrupted, and a borrowed CPU is home again when its borrower ends.

#### Scenario: Idle TLA CPUs are not lent while a TLA job waits

- **WHEN** a big TLA job waits and half the TLA CPUs are idle, and a test needs more than the general CPUs
- **THEN** the test waits

#### Scenario: A big job never borrows

- **WHEN** a big TLA job waits for TLA CPUs while the general CPUs are idle and no test waits
- **THEN** it waits for its own side

### Requirement: A reload applies to jobs admitted afterwards

Replacing the host config SHALL NOT change what a running job holds. A waiting TLA or Quint job SHALL
be admitted with the sizes of the config in force when it is admitted.

#### Scenario: A new size applies to a waiting job

- **WHEN** a job waits and a reload makes its size 2 CPUs
- **THEN** it is admitted with 2 CPUs
