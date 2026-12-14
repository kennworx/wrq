## ADDED Requirements

### Requirement: A job's detail says why its containers together ran out of memory
`GET /api/jobs/<id>` SHALL carry `oom_reason`: the recorded quota-breach reason with container readings, or the last sampled container readings for a kernel OOM, and `null` when no reason is available. The job page SHALL show one CPU meter and one memory meter for the whole job against its quota, say that a job with sidecars shares the quota among them, and show `oom_reason` when it is set. When per-container samples are present, it SHALL show their anonymous and file-cache memory as stacked histories; missing readings are gaps. Older samples without the split keep the existing memory graph.

#### Scenario: A job ended over its quota
- **WHEN** a job's containers together passed its quota of 8 GiB with `db` holding the most
- **THEN** `oom_reason` names the quota, largest container and available readings for each container, and the page shows it

#### Scenario: A job with no such ending
- **WHEN** the job has not passed its quota and has no kernel OOM reading
- **THEN** `oom_reason` is `null`

#### Scenario: Per-container memory history
- **WHEN** a running or ended job has per-container memory samples
- **THEN** the page shows stacked anonymous and file-cache histories by container and leaves gaps for missing readings

#### Scenario: Kernel OOM readings
- **WHEN** the kernel kills a container and the runner kept per-container readings
- **THEN** the detail and page show those last sampled readings, not a claim of measurements at the kill
