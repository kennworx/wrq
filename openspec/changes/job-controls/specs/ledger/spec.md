## ADDED Requirements

### Requirement: A waiting job can be held

A held job SHALL stay in the queue, with its position, and admission SHALL skip it until it is
released. A held job SHALL NOT block the jobs behind it, and SHALL NOT count as waiting when the
other side's idle CPUs are lent. Only a waiting job can be held or released.

#### Scenario: A held job is skipped until released
- **WHEN** a job of the highest priority is held and a lower one waits behind it with CPUs free
- **THEN** the lower one starts and the held one stays queued
- **AND** after the release the held one is admitted when its CPUs and memory are free

### Requirement: A running job can be frozen

Freezing a running job SHALL free its CPU ids at once and keep its memory counted against the usable
memory. Unfreezing SHALL give it the same CPU ids again as soon as every one of them is free, and
until then it SHALL stay frozen. Of two frozen jobs on the same CPU ids, one at a time SHALL come back.

#### Scenario: Freeze keeps the memory
- **WHEN** a job holding all CPUs and most of the memory is frozen and another job asks for the CPUs and more memory than is left
- **THEN** the other job waits for memory, and a smaller one starts on the freed CPUs

#### Scenario: Unfreeze waits for the CPUs
- **WHEN** a frozen job is unfrozen while another job holds its CPU ids
- **THEN** it stays frozen until that job ends, and then runs again on the same CPU ids
