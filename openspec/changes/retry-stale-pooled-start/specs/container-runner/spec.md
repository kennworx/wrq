## ADDED Requirements

### Requirement: Retry proven stale prepared starts in the pool

On an ordinary legacy pool start that opts in with runner-bound readiness, the runner SHALL check the ordinary prepared image claim before saving a new attempt. It SHALL distinguish a stale claim before acceptance from ambiguous execution. A fenced start SHALL still require a live image intake reservation. The placement lease path SHALL NOT use this retry.

#### Scenario: An ordinary prepared image goes stale before acceptance

- **WHEN** the one-shot start reply from the selected host and preparation's runner instance proves it did not accept the attempt
- **THEN** the pool SHALL release the resource grant and restore the original queue entry together
- **AND** the pool SHALL log the reason and require a fresh preparation before admitting the job again
- **AND** an already requested cancellation SHALL take precedence over retry

#### Scenario: Stale readiness repeats

- **WHEN** a start is refused after three re-preparations for that job
- **THEN** the pool SHALL end the job with the reason and release the grant, without another preparation

#### Scenario: The proof is absent or ambiguous

- **WHEN** the reply is lost, carries no refusal, or comes from another host or runner instance
- **THEN** the pool SHALL NOT requeue on the basis of that reply
