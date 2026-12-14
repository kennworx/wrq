## MODIFIED Requirements

### Requirement: Preserve output with retention
Stdout and stderr SHALL remain distinct timestamped records that can be interleaved. Ruex step
markers SHALL be recognized. Capped logs SHALL retain their head/tail and an omission marker.
Records SHALL retain monotonic sequences and newline termination across restart. Docker continuation
timestamps SHALL be removed; timestamp-shaped job payload SHALL remain unchanged.

Attempt-directory retention SHALL require that the coordinator's job is ended, that the exact
attempt's end is recorded, and that both ends meet the configured minimum age. The combined service
SHALL serialize the check and removal with submission. Split runners SHALL not prune attempt directories.
An absent `retention.attempts` SHALL mean 72 hours. Retention SHALL leave a durable expiration marker
that preserves the job verdict and reports expired logs, including during HTTP replay. The disk
admission floor SHALL NOT override the age. A combined service SHALL refuse to change the attempt
window through reload and require a restart instead.

#### Scenario: Long output survives recovery
- **WHEN** a log exceeds its cap and the runner restarts
- **THEN** retained head/tail records remain and replay does not duplicate recorded output

#### Scenario: A logical line spans daemon messages
- **WHEN** Docker splits a logical line across messages
- **THEN** replay preserves the logical line without injected daemon timestamps

#### Scenario: Final output has no newline
- **WHEN** an ended job's last stdout record has no newline
- **THEN** client replay preserves that absence

#### Scenario: The job has been queued again
- **WHEN** the coordinator has queued another attempt of the same job
- **THEN** retention keeps all of that job's attempt directories
