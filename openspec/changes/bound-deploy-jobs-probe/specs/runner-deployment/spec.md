## ADDED Requirements

### Requirement: Filter the deploy guard's job list

The live deploy guard SHALL request only queued, running and stopping jobs from the target coordinator. Its deadline SHALL be configurable on the deploy path without a host config change.

#### Scenario: A large ledger with an active Forgejo one-job

- **WHEN** the ledger has a large ended history and a running or stopping Forgejo one-job
- **THEN** the reply omits the history and deploy refuses before publishing, naming the active one-job, unless forced

#### Scenario: The filtered request does not answer in time

- **WHEN** the filtered job-list request reaches its configured deadline
- **THEN** deploy names the request and the deadline and refuses before publishing unless forced
- **AND** it does not retry with the full ledger listing
