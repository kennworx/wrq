## ADDED Requirements

### Requirement: CPU history percentile

The host config SHALL select the CPU figure used for measured demand with `admit_by_history.cpu_percentile`. It SHALL accept `median`, `p90` and `peak`, default to `p90`, and refuse any other value with an explanation. The host config API SHALL expose the selection.

The host SHALL also configure `cpu_history_attempts`, `cpu_min_attempts` and `cpu_live_window_secs` under `admit_by_history`, defaulting to 10, 3 and 30 respectively. Each SHALL be positive, and the minimum SHALL not exceed the history count. The host config API SHALL expose them.

#### Scenario: Default percentile
- **WHEN** a host config omits `cpu_percentile`
- **THEN** it selects `p90`

#### Scenario: Unknown percentile
- **WHEN** a host config gives a percentile other than `median`, `p90` or `peak`
- **THEN** loading the config fails and names the accepted values
