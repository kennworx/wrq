## ADDED Requirements

### Requirement: Live CPU availability
The Running list and job detail page SHALL say `no reading` for a live job without a CPU reading. For a reading older than 40 seconds they SHALL say `no reading, last N s ago` instead of rendering the sample as live CPU use.

#### Scenario: A running job has an old reading
- **WHEN** the last reading of a running job was 44 seconds ago
- **THEN** the page shows `no reading, last 44 s ago` instead of a CPU value

#### Scenario: An attempt has ended but cleanup has not finished
- **WHEN** an attempt has ended and still holds its reservation pending cleanup
- **THEN** the page reports it as Stopping, not Running
