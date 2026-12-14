## ADDED Requirements

### Requirement: Job detail includes a CPU profile

The job detail response SHALL include `usage_profile` from the grouping key's recent eligible attempts, excluding the requested attempt. It SHALL use the configured CPU history count and minimum, and expose 10-second steps with median CPU and attempt counts, attempts used, coverage, missing and partial attempt identities, and a reason when the minimum is not met. A running job SHALL include its elapsed position, current profile value and the mean and maximum of the next five minutes. An ended job SHALL include its own attempt's 10-second series. A missing metric store SHALL leave job detail available with an unavailable notice.

#### Scenario: Running job with enough history

- **WHEN** a running job has enough earlier attempts with raw samples
- **THEN** its detail includes profile steps and its current and expected CPU values

#### Scenario: Raw readings are missing

- **WHEN** an eligible attempt lacks its start record or raw samples
- **THEN** coverage names it as missing and it contributes no CPU value

#### Scenario: Ended job

- **WHEN** an ended job has retained raw samples for its current attempt
- **THEN** its detail includes the attempt's own 10-second series even if there is too little history for a profile
