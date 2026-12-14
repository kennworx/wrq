## ADDED Requirements

### Requirement: The coordinator applies host contact

The coordinator SHALL treat every answer from a host's runner as contact with that host and a
failed or timed-out call as a miss, SHALL advance every host's clock on each pass of its service
loop using the host config's contact times, and SHALL apply the decisions of the host state
machine: a host that is not up SHALL receive no placements, its queued jobs SHALL be placed on
other eligible hosts, and a TLA job pinned to it SHALL wait for it. Each running job SHALL carry
its contact state and the whole seconds of grace left while it is lost contact. A restart of the
coordinator SHALL restart every host's clock rather than count its own downtime as silence.

#### Scenario: A silent host is marked down

- **WHEN** a host's runner stops answering for `silent_after` and then `down_after`
- **THEN** the host is down, takes no placements, and a new job goes to another host

#### Scenario: A running job on a silent host

- **WHEN** a running job's host is silent
- **THEN** the job is shown as lost contact with the grace left, and its containers are left alone

#### Scenario: Grace passes

- **WHEN** a tick at or after the grace deadline is processed while the host is silent or down
- **THEN** the job ends `error: host lost` with the hint to resubmit, and a reply processed after
  that tick does not change the outcome, even if the reply and tick have the same timestamp
- **AND** its reservation is retained until cleanup or proof the attempt never started; a shared
  tests-pool reservation blocks new placements on that host while cleanup is unresolved

#### Scenario: The host returns first

- **WHEN** the coordinator processes a runner reply before an expiry tick, even at or after the
  grace deadline or at the same timestamp as the tick
- **THEN** the job is no longer lost contact, a still-running job keeps its reservation, and its
  containers and files decide how it ends

#### Scenario: The wrong runner replies

- **WHEN** a host's Docker context reaches the runner of another host
- **THEN** its reply is not contact with the host that was called, and the host takes no placements
  because of it

#### Scenario: A final observation on return

- **WHEN** the coordinator processes the returning host's first reply before the expiry tick and
  the reply shows the job ended or paused during the outage
- **THEN** the job is no longer lost contact and takes that outcome
