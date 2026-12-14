## ADDED Requirements

### Requirement: Retain independent kernel OOM evidence
The runner SHALL classify an attempt as oom when Docker reports OOMKilled OR independently
retained per-container cgroup v2 memory.events oom_kill evidence is positive. Saved timeout and
cancel reasons SHALL retain their existing precedence. Exit 137 alone SHALL remain failed(137),
and outcome exit codes SHALL remain unchanged. The runner SHALL NOT retry the job automatically.

On Linux the runner SHALL attempt observation before starting created containers and retain
positive evidence in the attempt directory before the runtime deletes the cgroup. Recovery
SHALL reuse retained evidence. Observation SHALL require no additional privilege, mount or
runtime change. It SHALL be best-effort: other platforms, inaccessible or missing cgroups,
missed short-lived cgroups, observation outages and failed or malformed evidence SHALL leave
Docker-only settlement available.

#### Scenario: Docker misses an OOM event
- **WHEN** Docker's flag is false but a container's positive oom_kill evidence was retained
- **THEN** the attempt ends oom even after its cgroup disappears or the runner restarts

#### Scenario: Exit code is not evidence
- **WHEN** the main service exits 137 without a Docker OOM flag or retained positive counter
- **THEN** the attempt ends failed(137)

#### Scenario: Host cannot expose cgroups
- **WHEN** the runner cannot read the container's cgroup or runs on a non-Linux host
- **THEN** Docker's OOMKilled flag remains the sole OOM evidence

#### Scenario: A saved stop reason wins
- **WHEN** the attempt has a saved timeout or cancel reason and positive OOM evidence
- **THEN** settlement preserves the saved reason

#### Scenario: Evidence publication fails
- **WHEN** writing or syncing a positive snapshot fails, or a staging write is interrupted
- **THEN** observation and recovery ignore incomplete staging files
- **AND** positive evidence is accepted only after the complete file and its publication are synced
