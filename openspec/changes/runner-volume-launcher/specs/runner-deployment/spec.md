## ADDED Requirements

### Requirement: Select a volume version at runner startup

Before reading the host config or opening the ledger for writes, the image's `wrq serve` launcher SHALL consider executable versions in the state volume whose readable manifest names the version directory, a protocol that can serve the image's clients and a ledger schema. It SHALL skip versions with a `failed` marker from a live version switch and those whose manifest schema is older than the ledger, and attempt the candidates in descending numeric version order. It reads the ledger read-only without taking the coordinator process lock before each candidate; with no ledger, every schema is eligible. If none can be started, it SHALL run the image's own service. An unreadable versions directory other than an absent directory SHALL be reported as a fault rather than treated as empty.

#### Scenario: A newer deployed version survives a container restart

- **WHEN** the volume has several eligible versions and the container starts
- **THEN** the launcher starts the newest eligible version with the same arguments before reading host config or ledger

#### Scenario: A live switch gave up the newest version

- **WHEN** the newest version's directory has a `failed` marker
- **THEN** the launcher skips it and considers the next eligible version

#### Scenario: An older schema cannot start

- **WHEN** a candidate's manifest names a ledger schema older than SQLite's current `user_version`, including committed WAL data
- **THEN** the launcher skips it without marking it bad, logs both schemas and the actual fallback, and considers the next candidate

#### Scenario: A candidate changes the ledger before failing

- **WHEN** a candidate migrates the ledger and then exits early
- **THEN** the launcher re-reads the schema before starting another candidate

#### Scenario: No ledger exists

- **WHEN** the volume has no ledger file
- **THEN** every manifest schema is eligible and the launcher does not create a ledger

#### Scenario: An unreadable ledger

- **WHEN** a candidate is considered and the ledger exists but its schema cannot be read
- **THEN** the launcher fails without starting a candidate or changing the ledger

#### Scenario: An executable cannot be spawned

- **WHEN** starting an eligible executable fails
- **THEN** the launcher tries the next eligible version, or the image's service when none remains

### Requirement: Inspect volume versions

`wrq version --runner --all` SHALL list the running version and the volume's version directories, including each readable manifest's protocol and ledger schema, any bad reason with the newest candidate recorded in its marker, and a schema-older skip. An unreadable bad marker SHALL be reported as bad with its read error. When a client URL is configured this operation SHALL use the generated HTTP contract, falling back to Docker exec only when the connection cannot be opened; without a URL it uses Docker exec.

#### Scenario: Inspect the volume

- **WHEN** the volume contains versions marked bad and skipped for an old ledger schema
- **THEN** the listing names all versions, their manifest facts, the bad marker's recorded newest candidate and those reasons

#### Scenario: The bad marker cannot be read

- **WHEN** reading a version's bad marker fails other than because it is absent
- **THEN** the inventory reports that it cannot read the marker rather than treating the version as unmarked

### Requirement: Retain versions for the launcher

The launcher SHALL pass its own protocol to its supervised child. After reconciliation and the launcher's `WRQ_READY_SECS` interval, conservatively measured from service start, the runner SHALL retain the newest three versions, the running version and the newest version with a readable matching manifest whose protocol accepts the launcher protocol and which has neither a bad marker nor a ledger-schema skip. It SHALL remove the other version directories individually, without touching the ledger. A removal failure SHALL be logged and SHALL NOT stop the service or prevent other removals. If the launcher protocol is unknown, pruning SHALL be skipped entirely and the inventory SHALL say `pruning skipped: launcher protocol unknown`. A stopping service SHALL NOT start pruning.

#### Scenario: Retention after successful startup

- **WHEN** the runner has reconciled its jobs and the launcher interval has elapsed
- **THEN** it removes candidates beyond the newest three, logging each as `wrq: pruned version <v>`, while keeping the running version and newest eligible launcher-compatible version

#### Scenario: The launcher protocol is unknown

- **WHEN** a direct run or older launcher supplies no launcher protocol
- **THEN** no version is removed and `wrq version --runner --all` explains that pruning was skipped

#### Scenario: An older launcher-compatible version is retained

- **WHEN** a switched runner's protocol is newer than the launcher's and its newest eligible launcher-compatible version is older than the newest three
- **THEN** that launcher-compatible version is kept

#### Scenario: A removal fails

- **WHEN** a candidate directory cannot be removed
- **THEN** the error is logged, the service continues and other candidates are still considered

### Requirement: Supervise a selected startup version

The updated image launcher SHALL supervise its selected child (including the image fallback) from spawn on host boot and unit restart, forward SIGTERM, SIGINT, SIGHUP and SIGQUIT, and wait for its exit. `service up` from that start is readiness. A step change or increasing completed count renews only the stall window (`WRQ_READY_STALL_SECS`, default 120 seconds, falling back to `WRQ_READY_SECS`). `WRQ_READY_MAX_SECS` (default 1800 seconds) is independent of progress. Zero stall disables only the stall deadline. On expiry the launcher SHALL kill and reap the child, record the reason and last known step in the volume version's `failed` marker, and try the next compatible version. Expiry of the final image fallback SHALL fail the launcher. A ready child or a child exiting after a forwarded stop signal SHALL supply the exit status. An ordinary volume start that exits before readiness without a stop signal SHALL be settled by the launcher crash-loop fallback requirement, with a bounded stderr tail or exit status. It SHALL NOT write a `bad` marker or immediately try another version on the first refusal.

A transition from a legacy predecessor SHALL use a unit restart, not a live version switch. Reliable supervised live handover requires a cooperative predecessor and target (#1244); the deploy script's restart rule is tracked in #1235. Older executables may retain a fixed in-service rollback timer. For a legacy start the readiness signal SHALL be a successful local `version` reply for that version without Recovering, from the supervised child on Linux. Each probe SHALL be independently bounded and SHALL NOT extend either readiness deadline. A volume-only reload SHALL NOT be treated as updating the launcher: boot and restart watchdog deployment requires the updated runner image and restarting the unit with it.

#### Scenario: A legacy start stays Recovering
- **WHEN** the legacy binary answers `version` only with Recovering and no startup step progresses
- **THEN** the launcher SHALL give up the start at the stall deadline

#### Scenario: Replacing a legacy predecessor
- **WHEN** an operator replaces a version that cannot publish a handover record
- **THEN** the operator SHALL restart the unit so the updated image launcher selects and watches the replacement from spawn

#### Scenario: Progress crosses the overall cap
- **WHEN** a start keeps advancing but has not reported readiness at the overall cap
- **THEN** the launcher SHALL give up that start even if the stall deadline has not expired or is disabled

#### Scenario: A startup refusal

- **WHEN** the newest candidate exits before readiness with an unknown config field on stderr
- **THEN** the refusal log names the field and the launcher exits for the unit to retry unless the crash-loop fallback threshold has been met and a known-good predecessor is eligible

#### Scenario: An existing bad marker becomes stale

- **WHEN** a newer candidate appears after a version was recorded bad
- **THEN** the earlier version may be tried again and its stale marker is removed

#### Scenario: The container is stopped

- **WHEN** SIGTERM reaches the launcher while its selected child runs
- **THEN** the launcher forwards SIGTERM to that child and waits for its exit
