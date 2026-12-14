## ADDED Requirements

### Requirement: CPU use in the Running table
The Running table SHALL show a CPU graph for each container job with samples, with a reference line at its CPU allocation and the latest measured value as text. The graph SHALL remain available at narrow widths. Only model jobs SHALL show states, rate and ETA, and those columns SHALL be absent when no model job is in the Running table.

#### Scenario: Only container jobs are running
- **WHEN** the Running table has container jobs and no model jobs
- **THEN** it shows a CPU column instead of States, Rate and ETA, and indicates when use is unavailable rather than reporting zero

#### Scenario: Container and model jobs are running
- **WHEN** the Running table has both container and model jobs
- **THEN** container rows show CPU graphs in the same space that model rows use for states, rate and ETA
