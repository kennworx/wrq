## ADDED Requirements

### Requirement: Host device write view

A host view SHALL include the configured device's known daily and approximate 24-hour write totals, actual window duration, threshold and alert level. The level SHALL be `warn` only above the daily threshold, `ok` at or below it and absent when the daily total is unknown. The view SHALL omit device writes when no device is configured.

#### Scenario: Total passes the threshold

- **WHEN** today's known writes exceed the host's daily warning threshold
- **THEN** its host view SHALL report `warn`

#### Scenario: Total is not known

- **WHEN** today's write total is unavailable
- **THEN** its host view SHALL omit the alert level rather than report `ok`

#### Scenario: Host measurement becomes stale

- **WHEN** the runner-info request fails, or the last observation or underlying sample reaches two hours old or belongs to a previous UTC day
- **THEN** the host view SHALL report unknown rather than reuse the old total or alert level
