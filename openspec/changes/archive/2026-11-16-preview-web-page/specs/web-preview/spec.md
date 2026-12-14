## ADDED Requirements

### Requirement: Disposable page preview
The developer SHALL be able to start the built page with the coordinator HTTP API backed by a disposable mixed-job fixture and a 500,000-record log, without starting a runner.

#### Scenario: Start and stop a preview
- **WHEN** the developer runs `just dev`
- **THEN** it prints the local address, serves the page and fixture API, and removes the preview container and store when stopped

### Requirement: Page screenshots
The developer SHALL be able to capture the queue, long-log job, hosts and history at narrow and wide widths using a browser in local Docker when those views exist.

#### Scenario: Capture screenshots
- **WHEN** the developer runs `just shots`
- **THEN** screenshots are written under `tmp/shots/`, their paths are printed, and the preview and browser containers stop

#### Scenario: Browser cannot start
- **WHEN** the browser container cannot start
- **THEN** the command reports that failure and removes the preview container
