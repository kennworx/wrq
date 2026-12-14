## ADDED Requirements

### Requirement: Operator stop of a contained image build

Discovery and stop SHALL use one explicit Docker exec target and select one runner. Containment SHALL be off by default and enabled only through an isolated canary runner's environment.

#### Scenario: Discover and stop a contained build

- **WHEN** the operator discovers active keys and idle times and stops a key on the same explicit target and host
- **THEN** the runner acknowledges only after the helper confirms the kill write on the owned slice and observes it empty, and the engine returns a terminal rejection for that generation
- **AND** the report does not claim any process received a signal
- **AND** the report identifies the slice and whether its removal was confirmed, without deleting images or logs

#### Scenario: No stop proof

- **WHEN** the helper or containment is missing, the helper refuses, or the engine does not return the required rejection
- **THEN** the operator receives no successful stop acknowledgment

#### Scenario: Lose the stop reply

- **WHEN** the coordinator loses the runner's stop reply, or the client loses the coordinator's reply
- **THEN** it reports an unknown outcome and does not repeat the request by key
