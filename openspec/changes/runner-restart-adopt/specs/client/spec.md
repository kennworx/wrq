## MODIFIED Requirements
### Requirement: Connection recovery
Clients SHALL retry a lost connection, in every command, for the configured wait
(`WRQ_RECONNECT_SECS`, 120 seconds by default) and resume logs after the last printed record. A
call that still has no answer after that wait SHALL exit 69 with a message that names the wait.

#### Scenario: Reconnect a foreground client
- **WHEN** the coordinator connection is lost
- **THEN** the client reports reconnecting and retries for its configured grace period
- **AND** resumes after the last emitted log record without duplicates

#### Scenario: A call during the start
- **WHEN** `status` is called while the service is starting
- **THEN** it retries and prints the answer once the service answers
- **AND** if the service never answers it exits 69 after the wait and says `gave up after waiting N s`
