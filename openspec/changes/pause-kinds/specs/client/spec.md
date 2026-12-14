## MODIFIED Requirements
### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i wrq-runner wrq vm VERB.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt

Incompatible versions SHALL be refused with the side and version to update. A single coordinator
SHALL commit queue, ledger, source and results through a storage trait, SQLite by default, with a
shared conformance suite for implementations. Protocol 5 SHALL carry a paused outcome as its kind
and text, which protocol 3 and 4 peers cannot parse, so protocol 5 SHALL serve protocol 5 only and
SHALL refuse protocol 3 and 4 with an update diagnostic: clients, runners and the coordinator are
updated together. Protocol 2 SHALL be refused with an update diagnostic.

#### Scenario: Previous protocol
- **WHEN** a protocol-4 or protocol-3 client sends a coordinator request
- **THEN** the coordinator refuses it with "protocol mismatch: client 4, coordinator 5; update the client to protocol 5"

#### Scenario: Unsupported protocol
- **WHEN** a protocol-2 client sends a coordinator request
- **THEN** the coordinator refuses it with an update diagnostic

#### Scenario: Paused job in a list
- **WHEN** a protocol-5 client lists a job paused at its cap
- **THEN** the response carries the pause as its kind `cap` and its text

## ADDED Requirements
### Requirement: Pause kinds in status and ls
`wrq status` and `wrq ls` SHALL name a paused job's kind in the phase column: `Paused` for the owner's pause, `AtCap` for a stop at the cap, `Interrupted` and `ResumeFailed` for the other two, and the outcome column SHALL show the pause's text. `wrq ls --paused` SHALL list the paused jobs that wait for the owner (the kinds `requested`, `interrupted` and `resume_failed`), `wrq ls --at-cap` the jobs stopped at their cap, and both flags together both lists. The job record of the HTTP API SHALL carry `pause`, null for a job that is not paused, else its `kind` and `text`, and for a cap stop `tla`: the cap, the running time, the probe and the estimate.

#### Scenario: Two lists
- **WHEN** a job is paused by the owner and another stopped at its cap
- **THEN** `wrq ls --paused` lists the first, `wrq ls --at-cap` the second, and both exit 75 as waited jobs do
