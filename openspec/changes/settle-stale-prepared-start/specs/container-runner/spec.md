## ADDED Requirements

### Requirement: Settle stale prepared container images before attempt persistence

For a container start using a prepared image claim, the runner SHALL check the versioned declared base image, if any, as well as ordinary prepared builds before saving the attempt. This SHALL NOT change placement lease starts.

#### Scenario: The declared base image disappears after readiness

- **WHEN** a prepared start checks a versioned declared base image that is no longer present
- **THEN** the runner SHALL refuse the stale preparation without saving the attempt

#### Scenario: The combined-service start ends before using the claim

- **WHEN** the start returns an error with a matching Ready token
- **THEN** it SHALL release that token without releasing a Starting claim or a newer token

#### Scenario: The combined service can retry

- **WHEN** a combined-service start proves its preparation stale before saving the attempt
- **THEN** the service SHALL release the CPU and memory grant and return the job to its original queue order for fresh preparation
- **AND** it SHALL log the re-preparation, honor a pending cancellation instead, and end with an error rather than re-preparing more than three times
