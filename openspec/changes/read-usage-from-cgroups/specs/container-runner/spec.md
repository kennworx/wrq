## ADDED Requirements

### Requirement: Container usage is read without a child process
The runner SHALL read the CPU and memory of its running containers from their cgroup v2 files, once
a second apart from the polls, and SHALL start no process for it. CPU SHALL be in thousandths of one
CPU, taken from the growth of the group's CPU time between two readings, and memory in bytes, the
group's current memory less its inactive file cache. A container whose group is not found SHALL be no
reading, and the job's previous live and peak usage SHALL stay.

#### Scenario: Two readings give a CPU rate
- **WHEN** a container's `usage_usec` grows by 1.5 CPU-seconds between two readings 2 seconds apart
- **THEN** its CPU is 750 thousandths of a CPU

#### Scenario: A container has no group
- **WHEN** no cgroup of a running container is found under the mounted tree
- **THEN** the container is no reading and the job's previous usage stays
