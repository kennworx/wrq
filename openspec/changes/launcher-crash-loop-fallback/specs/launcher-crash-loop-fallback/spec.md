## ADDED Requirements

### Requirement: Fall back after repeated ordinary startup exits

For an ordinary volume start, the launcher SHALL count consecutive exits of the same version before readiness within 90 seconds of launch, across launcher restarts on that host. Readiness resets the count. After five continuous minutes ready, the launcher SHALL enroll volume builds that advertise retention pin support using the known-good build pins from #1469. The last two distinct enrolled builds SHALL be pinned. On the third qualifying exit it SHALL select the newest older known-good version eligible to start and whose manifest ledger schema is at least the committed schema, then exclude the failing version with a `failed` marker until the operator removes it. Without such a predecessor the launcher SHALL keep the current version eligible and report why. The launcher SHALL log each qualifying exit and report the fallback or blocked crash loop in status and `/api/config` when a service that supports the notice is answering. Apply and watchdog guards remain independent.

#### Scenario: Compatible known-good predecessor

- **WHEN** the current version exits before readiness within 90 seconds three times in a row
- **AND** an older known-good version can read the committed ledger
- **THEN** the launcher marks the current version failed and starts the known-good version without restoring the ledger

#### Scenario: No eligible predecessor

- **WHEN** the third qualifying exit has no eligible older known-good version
- **THEN** the launcher leaves the current version eligible for the next start and records why fallback was blocked

#### Scenario: Readiness interrupts a streak

- **WHEN** a version reaches readiness after two qualifying exits
- **THEN** its next qualifying exit is counted as the first failure
