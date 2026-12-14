## ADDED Requirements

### Requirement: Show assigned host contact

Status and ls SHALL show the assigned host and its current state in readable text and JSON. For a
lost-contact job they SHALL also show lost contact and the whole seconds of grace remaining.

#### Scenario: A host is silent

- **WHEN** status or ls reports a job whose assigned host is currently silent
- **THEN** text identifies the host and its current silent state, and JSON carries `host_state` as `silent`
- **AND** a lost-contact job with 42 seconds of grace left shows `lost contact (42s left)` in text
  and carries its contact state and `grace_left_secs` in JSON

#### Scenario: An ended job's host is down

- **WHEN** status or ls reports an ended job whose assigned host is currently down
- **THEN** the host state shown is the current `down` state, not the state at the job's end

#### Scenario: A host restarted

- **WHEN** a job ended because its host restarted
- **THEN** status and ls show the job's `error: interrupted by a host restart` outcome
