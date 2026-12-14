## ADDED Requirements

### Requirement: Admission reserves memory for sized tmpfs mounts

For a new container submission, wrq SHALL require a positive literal size for each service-level `tmpfs:` mount or long-form `type: tmpfs` volume mount in the Compose services the job starts. It SHALL add the sum of those sizes, rounded up to MiB, to the declared memory. This total SHALL fit usable host memory. The declared memory alone SHALL fit the existing cap applicable to the CPU grant. wrq SHALL refuse a job for which no host can grant that total, not clamp it. When a cap or host memory blocks a waiting job, wrq SHALL state the limiting amount and the full demand with its memory and tmpfs parts. The queue views SHALL expose the split for waiting jobs with tmpfs in an optional field. wrq SHALL use the total for the runtime memory limit and SHALL NOT discount it by history. wrq SHALL leave the declared tmpfs mounts and Compose commands unchanged.

#### Scenario: The tmpfs sizes fit on top of the declared memory

- **WHEN** a job declares 128 MiB and its main service and dependency declare 256 MiB and 1 GiB tmpfs mounts on a host that can grant 1408 MiB
- **THEN** the admission and the job's runtime memory limit are 1408 MiB, and the job list and detail show that total while the job waits and after admission

#### Scenario: A service has an unbounded mount

- **WHEN** a started service's tmpfs mount has no positive literal size
- **THEN** submission is refused with the service and mount named

#### Scenario: Tmpfs does not count against a CPU route's memory cap

- **WHEN** an 8-CPU job declares 8 GiB plus 2624 MiB of tmpfs and an idle 16-CPU pool has an 8 GiB cap and enough host memory
- **THEN** the job can start on that pool and is charged 10816 MiB against host memory

#### Scenario: The host cannot grant the combined size

- **WHEN** the full memory demand cannot fit usable memory or the declared memory alone exceeds the cap of every otherwise available CPU grant
- **THEN** submission is refused and the reason states the limiting memory or cap
