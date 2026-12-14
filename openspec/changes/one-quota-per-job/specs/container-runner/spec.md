## ADDED Requirements

### Requirement: The containers of a job share its memory quota
Every container of a job is limited to the job's memory quota by the kernel. While the attempt runs, the runner SHALL sum non-reclaimable memory from its containers' cgroup samples and, when the sum passes the quota, SHALL stop the job and end it out of memory, even if only one container answered. If a required cgroup field is missing, it falls back to current memory less inactive file cache. The attempt SHALL carry a reason naming the quota, the largest container, and each answering container's usage and anon, file and current memory; an incomplete split is marked unavailable. A kernel-killed job SHALL carry the last available per-container anon, file and current readings, explicitly labelled as last sampled, when any are available.

#### Scenario: Two containers, each below the quota
- **WHEN** a job with a quota of 32 MiB has its service holding 12 MiB and its sidecar `db` 24 MiB
- **THEN** the job ends out of memory, naming `db` as largest and listing both containers with their usage and available anon, file and current readings

#### Scenario: A kernel kill after a sample
- **WHEN** the kernel kills a container after readings of the job's containers were saved
- **THEN** the reason lists the last sampled anon, file and current memory for each available container, without claiming the readings were taken at the kill

#### Scenario: Within the quota between them
- **WHEN** the same containers hold 12 MiB and 20 MiB
- **THEN** the job keeps running and its usage is 32 MiB

#### Scenario: One container
- **WHEN** only one container answered the samples and its measured non-reclaimable memory passes the quota
- **THEN** the runner stops the job out of memory
