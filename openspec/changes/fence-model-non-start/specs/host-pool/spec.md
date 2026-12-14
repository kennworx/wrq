## ADDED Requirements

### Requirement: Attempt-bound model non-start proof

Before model admission the coordinator SHALL learn whether the runner supports the fence, and retain the supporting runner's instance in the admission record. It SHALL release an active reservation or a host-loss CPU hold on non-start only when the placed runner instance names the exact attempt and has durably refused delayed starts through every start verb.

#### Scenario: Coordinator stops before it sends the start

- **WHEN** the coordinator restarts after saving model admission but before sending the start, the attempt becomes host lost, and the bound runner durably closes the attempt's start permission
- **THEN** the runner reports non-start for the exact attempt and the coordinator releases the hold without changing the host-lost outcome; a new attempt can be admitted

#### Scenario: Non-start is not proved

- **WHEN** the reply reports absence alone or comes from another host or runner instance or names a different attempt
- **THEN** that report SHALL NOT release the hold

#### Scenario: The runner already accepted the start

- **WHEN** a bound runner has evidence of a start before the recovery request, including a legacy start
- **THEN** it SHALL NOT report non-start, even if the attempt's facts are missing; if the attempt is reported running, the hold stays and names that reason
