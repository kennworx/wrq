## ADDED Requirements

### Requirement: Foreground reconnect window

The coordinator SHALL use at least the client's declared lease window, if present, and SHALL preserve it across restart. The coordinator SHALL reject a window above 3,600 seconds or a window submitted without a foreground lease. An expired foreground lease SHALL cancel the job with a note explaining the expiry.

#### Scenario: HTTP route temporarily unavailable

- **WHEN** log replay or foreground lease renewal gets an HTTP 404 without a coordinator refusal
- **THEN** the client retries within its reconnect window rather than treating the job as missing
- **AND** it returns exit code 69 if the route stays unavailable until that window runs out
