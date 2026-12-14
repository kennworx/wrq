## ADDED Requirements

### Requirement: Record the level series
The supervisor SHALL record new deeper level ranges and ten-second heartbeat samples in a
durable database while the checker runs. Each sample SHALL include running and wall time, the
latest counters, progress resolution, cgroup memory, checker RSS and bounded metadir and
checkpoint disk measurements. It SHALL mark unavailable or incomplete measurements.

#### Scenario: Progress spans several levels
- **WHEN** a progress line first reports a depth more than one level beyond the previous level
- **THEN** one sample records the covered range and the distinct-state growth without distributing it among levels

#### Scenario: Long level
- **WHEN** no deeper level appears for ten seconds
- **THEN** a heartbeat records the latest counters and resources

#### Scenario: Resume a paused check
- **WHEN** an attempt resumes a retained checkpoint
- **THEN** its series includes the earlier samples, marks the resume and continues running time and the level baseline

#### Scenario: Resume after a failed recovery
- **WHEN** a recovery fails and a later attempt resumes the same kept checkpoint
- **THEN** the later series retains samples and resume markers from the failed recovery as well

#### Scenario: Interrupted attempt
- **WHEN** the supervisor or container is killed after committed samples
- **THEN** the runner can read those samples after observing the stopped attempt

#### Scenario: Series reaches its limit
- **WHEN** the series exceeds its record limit
- **THEN** older adjacent records are merged and the affected ranges and resume counts remain marked
