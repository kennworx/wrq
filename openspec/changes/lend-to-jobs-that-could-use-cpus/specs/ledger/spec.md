## MODIFIED Requirements

### Requirement: Home CPUs and lending

Each side's listed CPUs are its home. A job SHALL take home CPUs first, and SHALL borrow the other
side's idle CPUs only for the rest, only while no job of the other side waits that could use them,
and only if the job may borrow. A waiting job could use them when it is not held and fits the memory
free now, so that only CPUs stand between it and a start; a job that waits for memory, disk space or
a hold SHALL NOT block a loan. A container job may borrow; a TLA or Quint job may as its size's
`may_borrow` says. A running job SHALL never be interrupted, and a borrowed CPU is home again when
its borrower ends.

#### Scenario: Idle TLA CPUs are not lent while a TLA job waits

- **WHEN** a big TLA job waits and half the TLA CPUs are idle, and a test needs more than the general CPUs
- **THEN** the test waits

#### Scenario: A TLA job that waits for memory does not stop a loan

- **WHEN** a Quint job waits for memory, 4 TLA CPUs are idle, and a 4-CPU test waits for CPUs
- **THEN** the test is admitted on the 4 TLA CPUs

#### Scenario: A TLA job that fits memory is not delayed by a loan

- **WHEN** the same scene has a Quint job that fits the free memory and needs 4 CPUs
- **THEN** the Quint job is admitted on the TLA CPUs and the test waits, its reason naming the Quint job

#### Scenario: A big job never borrows

- **WHEN** a big TLA job waits for TLA CPUs while the general CPUs are idle and no test waits
- **THEN** it waits for its own side

## ADDED Requirements

### Requirement: A waiting reason says what is true

A waiting job's reason SHALL name the obstacle: `memory (N GiB needed, M GiB free)` when its memory
does not fit, and, when lending is the obstacle, the job of the other side that would use the idle
CPUs.

#### Scenario: A job waits for memory

- **WHEN** a job needing 2 GiB waits with 1 GiB of usable memory free
- **THEN** its reason is `memory (2 GiB needed, 1 GiB free)`
