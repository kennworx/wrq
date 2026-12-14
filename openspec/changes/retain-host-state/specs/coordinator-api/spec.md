## ADDED Requirements

### Requirement: Age unreferenced job archives
A sweep SHALL keep input archives and trees referenced by queued, held, running, or resumable jobs.
It SHALL remove unreferenced inputs whose modification time is at least `retention.archives` old,
defaulting to 72 hours. This replaces immediate unreferenced-input deletion.

#### Scenario: An old input is shared with a queued job
- **WHEN** one job ends while a queued job still references the same input
- **THEN** the sweep keeps the input even when it is older than the window
