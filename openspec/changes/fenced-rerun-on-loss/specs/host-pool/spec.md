## ADDED Requirements

### Requirement: Bounded rerun after fenced placement loss

An opted-in job SHALL return to its original queue entry with the same job id and a fresh attempt identity after fenced placement take-back, unless cancellation was requested or the configured loss limit is reached. The default limit is three fenced losses including the original attempt. The old attempt's reservation SHALL remain until its owning runner proves cleanup; stale execution and settlement reports SHALL NOT affect the successor. Legacy placement loss SHALL remain terminal regardless of consent.

#### Scenario: Lost preparation
- **WHEN** a recorded preparation for an opted-in placement reaches host-loss grace or preparation expiry without an issued grant, and the job is below the loss limit
- **THEN** the job is queued once with a new identity and the old attempt cannot launch

#### Scenario: Lost settlement
- **WHEN** an opted-in placement reaches take-back without delivering its verified-stop settlement report and the job is below the loss limit
- **THEN** the job is queued once with a new identity and a late report cannot change its outcome

#### Scenario: Runner lacks successor support
- **WHEN** no eligible, ready runner advertises both the placement fence and successor support
- **THEN** the successor remains queued and is not sent through the legacy start path

#### Scenario: A non-initial attempt is not a successor
- **WHEN** a runner receives a prepare request for a non-initial attempt not designated as a fenced-loss successor of that job
- **THEN** it refuses the request before creating any containers
