## MODIFIED Requirements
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
