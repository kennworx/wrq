## ADDED Requirements

### Requirement: Evidence-aware runner memory-kill check
The runner's memory-exhaustion integration check SHALL probe access to a live
container's cgroup v2 memory.events. It SHALL require oom when that source is
readable, Docker reports OOMKilled, or positive kernel evidence was retained. Otherwise
it SHALL permit oom or failed(137), print the missing source, and retain evidence-source and Docker-state
diagnostics. This test allowance SHALL NOT change production outcome rules.

#### Scenario: Kernel source is unavailable
- **WHEN** the known memory-exhaustion fixture has no readable cgroups, retained evidence or Docker OOM flag
- **THEN** its check accepts only oom or failed(137) and prints the missing source

#### Scenario: Kernel source is available
- **WHEN** the probe can read memory.events, Docker reports OOMKilled, or positive evidence was retained
- **THEN** the memory-exhaustion check requires oom

#### Scenario: Explicit exit 137
- **WHEN** a container explicitly exits 137 without OOM evidence
- **THEN** its existing integration check still requires failed(137)
