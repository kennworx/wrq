## ADDED Requirements

### Requirement: Host consent for privileged jobs
Host config MAY set top-level boolean `allow_privileged`. An omitted switch SHALL
be false, including when restoring older snapshots. The job-host example SHALL keep it false.

#### Scenario: Default host
- **WHEN** the host config omits `allow_privileged`
- **THEN** the host refuses privileged jobs

#### Scenario: Explicit host consent
- **WHEN** the host config sets `allow_privileged = true`
- **THEN** the host permits privileged jobs only with matching job-file consent
