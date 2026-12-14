## ADDED Requirements

### Requirement: Recognize a completed Podman stopped state
The runner SHALL settle a non-running main container reported as `stopped` exactly as `exited`
when valid `StartedAt` and `FinishedAt` timestamps show a nonzero start and a later finish.
Existing outcome and exit-code precedence SHALL remain unchanged. Running containers SHALL
continue observation, and created or unfinished non-running containers SHALL retain the
interrupted-start error rather than pass.

#### Scenario: Podman briefly reports stopped before exited
- **WHEN** inspect reports stopped, Running=false and a completed finish after start
- **THEN** settlement uses the exit code, OOM evidence and timeout as for exited

#### Scenario: The main container has not completed
- **WHEN** the container is running, created, or stopped without valid completed timestamps
- **THEN** it is not classified as passed or failed from its exit code
