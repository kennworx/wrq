## MODIFIED Requirements

### Requirement: Preserve output with retention
Stdout and stderr SHALL remain distinct timestamped records that can be interleaved. Ruex step
markers SHALL be recognized. Capped logs SHALL retain their head/tail and an omission marker.
Retention SHALL evict only finished attempts, oldest first, on age or disk-floor limits. Records
SHALL retain monotonic sequences and newline termination across restart. Docker continuation
timestamps SHALL be removed; timestamp-shaped job payload SHALL remain unchanged.

#### Scenario: Long output survives recovery
- **WHEN** a log exceeds its cap and the runner restarts
- **THEN** retained head/tail records remain and replay does not duplicate recorded output

#### Scenario: A logical line spans daemon messages
- **WHEN** stdout or stderr emits a line longer than Docker's message chunk size
- **THEN** the retained line contains the original payload without injected daemon timestamps
- **AND** any timestamp text printed by the job and the following lines are preserved

#### Scenario: Final output has no newline
- **WHEN** an ended job's last stdout record has no newline
- **THEN** client replay preserves that absence
