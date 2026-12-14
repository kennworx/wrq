## ADDED Requirements

### Requirement: Prepare a staged runner version for an in-place switch

Internal apply preparation SHALL validate complete current and staged volume versions and their manifests, and SHALL require confirmation of a schema change. The ledger backup SHALL be consistent, precede the handoff, and retain the newest three backups. The handoff SHALL use the existing in-place switch at a quiet point, refusing while an image build or a prune apply is in flight.

#### Scenario: The current executable exists only in the image

- **WHEN** internal apply preparation finds no complete current volume version
- **THEN** the refusal and the version record direct the operator to bootstrap with `just runner-deploy` first, without taking a backup or changing a version marker

#### Scenario: A checked candidate waits for a quiet point

- **WHEN** a staged version has passed validation and the backup is complete
- **THEN** the coordinator can hand it to the existing switch only when no conflicting work is in flight

### Requirement: Settle an internal apply durably

The coordinator SHALL record the switch intent before exec and check the target's health before recording Applied. The health check SHALL have a deadline (`[update].health_secs`, default 120 seconds).

#### Scenario: The ledger is still opening at the deadline

- **WHEN** the watchdog expires while the ledger-open interlock is held
- **THEN** it durably marks the target failed outside SQLite and exits without execing the predecessor
- **AND** the launcher checks the committed schema under the coordinator state lock and records the failure before starting a predecessor, even if that executable ignores the intent
- **AND** if the predecessor cannot read the committed schema, the launcher records and reports the refusal without invoking it
- **AND** no backup is restored automatically before #1233; the operator restores the latest consistent pre-migration backup with the runner stopped

### Requirement: Explicit runner apply and rollback

The combined service SHALL accept `apply` with an optional staged version (newest by default) and require `confirm_schema` for a schema change. `rollback` SHALL target the running version's recorded predecessor, refuse a predecessor that cannot read the committed ledger schema, and refuse without a launcher that supports settlement at readiness. Manual rollback SHALL persist an intent separate from apply and SHALL mark the source ineligible and record the operator request only after the launcher observes predecessor readiness. Failed startup SHALL leave the source eligible. The CLI SHALL send explicit confirmation only when `--confirm-schema` is given to `update apply`.

#### Scenario: The switch was scheduled

- **WHEN** either command passes the quiet-point checks
- **THEN** the reply identifies the scheduled target and the operator can read the eventual outcome from update history
