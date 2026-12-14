## ADDED Requirements

### Requirement: Generated runner contract

The project SHALL generate the runner HTTP client and irpc protocol from the same TypeSpec contract and expose the same API trait to both. The generated client SHALL also be callable over the existing exec transport with the runner's JSON reply fields and errors preserved. This change SHALL NOT introduce a runner listener or change current coordinator dispatch.

#### Scenario: The generated client calls an existing runner

- **WHEN** the generated client calls a runner verb over Docker-context exec
- **THEN** it receives the same reply fields as a direct `wrq vm` call to that verb, including any runner error in the reply envelope
- **AND** an exec transport failure is distinct from a runner error
