## MODIFIED Requirements

### Requirement: Contain log collection faults within the attempt
The runner SHALL contain failed log collection within its attempt. For daemon log HTTP 4xx and
5xx responses, it SHALL retry the affected stream once after a short interval. If the retry also
returns an HTTP 4xx or 5xx, it SHALL record `log capture failed: HTTP <status> (container <id>)`
in the job note, leave that stream's replay position unchanged and continue observation. Other
streams SHALL remain independently readable. The container's observed state and exit SHALL decide
the outcome, subject to the existing stop, timeout and OOM rules; a missing main container without
a known exit SHALL remain an error.

For other log faults, including invalid or truncated frame headers, timestamps or payloads, the
runner SHALL end the attempt with an error outcome and an explanatory diagnostic. It SHALL save
the ended attempt before labelled cleanup, and SHALL NOT terminate the coordinator from the log
fault or leave the attempt Running. Subsequent observation SHALL preserve that outcome.

#### Scenario: Persistent HTTP failure and a successful exit
- **WHEN** the daemon log endpoint responds with HTTP 404 or 500 on both requests for a stream
- **AND** the main container exits zero
- **THEN** the attempt ends passed with a job note naming the HTTP status and container id
- **AND** the runner retains output available from other streams

#### Scenario: Persistent HTTP failure and a nonzero exit
- **WHEN** the daemon log endpoint responds with HTTP 404 or 500 on both requests for a stream
- **AND** the main container exits nonzero
- **THEN** the attempt ends failed with that exit code and a job note naming the HTTP status and container id

#### Scenario: A transient HTTP failure
- **WHEN** a stream's log request receives HTTP 404 or 500 and its retry succeeds
- **THEN** the runner retains the returned lines without loss or a persistent-failure note

#### Scenario: A container is missing with no known exit
- **WHEN** the main container is missing and no exit is known
- **THEN** the attempt ends error with its reason in words rather than passed

#### Scenario: A corrupt log frame is observed
- **WHEN** an active attempt's log response contains a corrupt frame
- **THEN** it ends error with a line describing the log fault
- **AND** subsequent observation returns the same saved outcome without rereading the frame
- **AND** other attempts remain available for observation
