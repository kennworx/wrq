## ADDED Requirements

### Requirement: Lost-contact grace after coordinator restart

On restart, the coordinator SHALL keep running jobs already marked lost contact in that state and restart their grace from the restart time. It SHALL report the whole seconds left on this new grace. Resetting the host clock SHALL NOT count as a runner reply or make the host eligible for placement. Without a reply, the job SHALL end `error: host lost` at the first tick at or after both renewed silence and the grace deadline.

#### Scenario: The first tick straddles the silence boundary

- **GIVEN** a job was already lost contact when the coordinator restarted at 600000 ms with the default policy
- **WHEN** no runner reply arrives and the first tick is at 629999 ms or 630000 ms
- **THEN** the job is still lost contact and the grace deadline is 1200000 ms in both cases

#### Scenario: The runner replies during renewed grace

- **WHEN** the runner replies before a lost-contact job expires
- **THEN** the job is no longer lost contact and its containers and files decide how it ends
