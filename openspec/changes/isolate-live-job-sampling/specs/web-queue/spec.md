## ADDED Requirements

### Requirement: Explain an unavailable live CPU reading
The Running list and job detail page SHALL show the reason a live CPU reading is unavailable, along with the age of its last successful reading when known.

#### Scenario: The sampler reports a timeout for a job
- **WHEN** the page receives an unavailable CPU reading with a timeout reason
- **THEN** it names the timeout beside a reading at most 40 seconds old, or names it as the reason no current reading is available

#### Scenario: Some containers supplied a rate
- **WHEN** the page receives a recent partial CPU reading
- **THEN** it displays the measured rate and names a container whose rate is missing
