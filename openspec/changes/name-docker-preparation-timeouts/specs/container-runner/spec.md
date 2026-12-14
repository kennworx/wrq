## ADDED Requirements

### Requirement: Retry idempotent Docker preparation timeouts

During job preparation, a bounded Docker inspection or named volume creation that times out SHALL be retried once in the same admission at its existing bound. The runner SHALL record the retry as a phase line in its journal. The retry SHALL NOT restart the job or replay a non-idempotent Docker operation.

#### Scenario: The retry completes
- **WHEN** an idempotent preparation call times out and then completes successfully on retry
- **THEN** preparation continues in the same admission

#### Scenario: Both calls time out
- **WHEN** the retry also times out
- **THEN** the job error shown in the job record and client output names the Docker operation and its bound without exposing sensitive arguments or host paths

#### Scenario: The pool loses the start reply
- **WHEN** a start ends with a preparation timeout before launching a container, after its reply was lost
- **THEN** the pool can recover the named preparation refusal from the runner without replaying the start
