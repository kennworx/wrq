## ADDED Requirements
### Requirement: Answer while recovering
The service SHALL reconcile the persisted attempts with Docker (adopting the containers of running
jobs by label) on a thread of its own, and SHALL answer requests and the page meanwhile. While it
does, each response SHALL say it is recovering and how many running jobs it checks, the jobs
listed SHALL be the ledger's, and no job SHALL be admitted until the reconcile is done.

#### Scenario: A runner-only restart
- **WHEN** the runner restarts while a job's containers keep running
- **THEN** the start adopts the containers without replacing them
- **AND** the job ends with its own outcome and the output it wrote after the restart

#### Scenario: A slow reconcile
- **WHEN** the reconcile with Docker takes many seconds
- **THEN** `status` answers at once with the ledger's jobs and says recovering, and exits 0
- **AND** once it is done the response says nothing of recovery
