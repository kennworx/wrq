## MODIFIED Requirements

### Requirement: Submission and cache
Submit SHALL accept TLA jobs and --size. Run SHALL refuse TLA and Quint by default with advice
to use submit and wait, controlled by host config. The coordinator SHALL verify submitted
identity and content, use the ledger's TLA size demand, and reuse only passed or unexpected
results. Timeouts, cancellation, oom and host errors SHALL be requeued.

#### Scenario: Cached result
- **WHEN** the same content with a Passed or Unexpected result is submitted again
- **THEN** that result is returned without new admission

#### Scenario: Cancelled content
- **WHEN** cancelled content is submitted again
- **THEN** it is queued again with no previous outcome
