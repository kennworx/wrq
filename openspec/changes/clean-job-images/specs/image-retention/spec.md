## ADDED Requirements

### Requirement: Read-only job-image cleanup preview

The single-host runner SHALL preview images eligible for the image sweep, including count, estimated size, newest and oldest, and counts kept by reason. An explicit age override SHALL change the ordinary job image age and require managed dangling images to be older than that age without relaxing prepared image or other protections. Inventory inspection SHALL be batched and the preview SHALL NOT delete images or write sweep reservations.

#### Scenario: Preview the existing image inventory
- **WHEN** an operator previews cleanup, even while the queue is held
- **THEN** the report describes candidates and kept images and removes nothing

#### Scenario: Preview with only one confirmation flag
- **WHEN** an operator invokes cleanup with just `--yes` or just `--engine-quiescent`
- **THEN** the command reports the read-only preview and removes nothing
