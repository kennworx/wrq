## MODIFIED Requirements
### Requirement: Repeatable runner deployment
The repository SHALL provide a runner image and recipes to build, start and stop it on the configured Docker host, retaining state and config in named volumes. On SIGTERM the runner SHALL stop placing work, wait at most 100 seconds for its in-flight calls, record on each running job that the runner stopped, save the ledger and exit 0, leaving the jobs' containers running.

#### Scenario: Upgrade the runner
- **WHEN** the operator builds the replacement image, finishes foreground jobs, then stops the runner and starts the new image
- **THEN** the stop drains in-flight calls, submitted sibling jobs remain running and the state volume is retained

#### Scenario: A job running at a stop survives it
- **WHEN** the runner receives SIGTERM while a job runs and the job's containers survive
- **THEN** the runner exits 0, and the next start adopts the job, which ends with its own outcome

#### Scenario: A job lost with the stop
- **WHEN** the runner receives SIGTERM while a job runs and its containers are gone at the next start, as after a host stop
- **THEN** the job ends with exit code 70 and the reason `interrupted by a runner stop`, with its logs kept

#### Scenario: A stop that outlasts its budget
- **WHEN** an in-flight call is still running 100 seconds after SIGTERM
- **THEN** the runner saves the ledger and exits, and the next start settles that job from its files and Docker

#### Scenario: Stale state after a kill
- **WHEN** the runner was killed and left its lock file, socket file and a write-ahead log
- **THEN** the next start takes the lock, replaces the socket and opens the ledger

#### Scenario: Existing container
- **WHEN** a container already uses the runner name
- **THEN** startup refuses before changing its configuration
