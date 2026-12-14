## MODIFIED Requirements

### Requirement: Preserve output with retention
Stdout and stderr SHALL remain distinct timestamped records that can be interleaved. Ruex step
markers SHALL be recognized. A capped log SHALL keep its head and tail and an omission marker.
Retention SHALL evict only finished attempts, oldest first, when their age expires or free disk
is below the host floor. Docker continuation-message timestamps SHALL NOT become part of the job's
payload, and timestamp-shaped text printed by the job SHALL remain unchanged.

#### Scenario: Long output survives recovery
- **WHEN** a log exceeds its cap and the runner restarts
- **THEN** retained head/tail records remain and replay does not duplicate recorded output

#### Scenario: A logical line spans daemon messages
- **WHEN** stdout or stderr emits a line longer than Docker's message chunk size
- **THEN** the retained line contains the original payload without injected daemon timestamps
- **AND** any timestamp text printed by the job and the following lines are preserved
