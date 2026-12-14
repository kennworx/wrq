## ADDED Requirements

### Requirement: Check a version before switching to it

A version SHALL have a `manifest.toml` beside its binary with `version`, `protocol` and `ledger_schema`. Before a runner switches, it SHALL refuse the version, with the reason, applying neither the switch nor the host config read with it, unless the manifest names the version of its directory, the protocol can serve the clients of the running version's protocol (the same or the next), the ledger schema is not below that of the ledger, and the binary run as `wrq version --check` answers in time with the same protocol and ledger schema as the manifest.

#### Scenario: A protocol that cannot serve the clients

- **WHEN** the manifest of the newest version names a protocol that cannot serve the running version's clients and `wrq reload` is run
- **THEN** it exits non-zero naming the version and the protocol, the runner keeps its binary and its host config, and the jobs are untouched

#### Scenario: A binary that does not match its manifest

- **WHEN** the binary reports another ledger schema than its manifest
- **THEN** the version is refused

#### Scenario: No manifest

- **WHEN** the version has no readable `manifest.toml`
- **THEN** the version is refused

### Requirement: Refuse a ledger of a newer schema

A build SHALL refuse to open a ledger whose schema is above the one it reads, before changing anything in it. A ledger SHALL be migrated only by a build that opens it, which a switch does only after the check passed. A version that raises the ledger schema therefore cannot be rolled back to the one before it once it has migrated the ledger, which the operator guide SHALL say, with the advice to back the ledger up first.

#### Scenario: A rolled-back version meets a newer ledger

- **WHEN** a build opens a ledger of a higher schema
- **THEN** it fails with the two schemas named and the ledger is unchanged

#### Scenario: A version that raised the schema is not rolled back to the one before

- **WHEN** a switched-to version has migrated the ledger to a higher schema and is then given up
- **THEN** the version exec'd back refuses the ledger, and the guide has told the operator to back the ledger up before such a deploy

### Requirement: Give up a version that does not become ready

A runner started by a switch SHALL become ready, having reconciled the running jobs, within `WRQ_READY_SECS` (default 120). When it does not, or when its service ends in error first, or when its binary does not start, the runner SHALL record the failure in `versions/<version>/failed` and the log, and `exec` the version before it in the same process with the listening socket. A version so given up SHALL NOT be switched to again.

#### Scenario: A version that never becomes ready

- **WHEN** a switched-to version is not ready within the time allowed
- **THEN** the runner keeps its pid, runs the version before it again, the running jobs' containers are the same, and `versions/<version>/failed` says why

#### Scenario: A given-up version is skipped

- **WHEN** `wrq reload` is run after a version was given up and nothing else is newer
- **THEN** it prints `host config reloaded` and does not switch

### Requirement: Keep the newest three versions

Version retention SHALL follow the launcher-aware retention requirement in `runner-volume-launcher`: keep the newest three, the running version and the newest eligible launcher-compatible version, and skip pruning when the launcher protocol is unknown.

#### Scenario: Old versions are removed

- **WHEN** the volume holds five versions, the runner has reconciled and the launcher interval has elapsed, with a known launcher protocol
- **THEN** versions outside the retained set are removed; a switched-from version is not retained solely for that reason
