## ADDED Requirements

### Requirement: Thread CPU report in runner status

The Linux coordinator SHALL sample process CPU and CPU by kernel thread name. `wrq status --runner` SHALL show both in CPU seconds since process start and for approximately the last minute, excluding child processes. Sampled thread CPU retains already observed time after threads exit but can miss work between samples. The process total SHALL count that work independently of the thread samples. The existing runner-use figures SHALL remain unchanged.

#### Scenario: A named pool used CPU

- **WHEN** threads named `http-worker` have 2310 observed CPU milliseconds since start and 450 observed CPU milliseconds over the most recent minute
- **THEN** runner status shows `http-worker: 2.310 s since start, 0.450 s last minute`

#### Scenario: The sampler has less than a minute of history

- **WHEN** the report has no minute baseline
- **THEN** runner status shows the totals and marks the minute figures unavailable

#### Scenario: The runner has no thread CPU report

- **WHEN** the version reply omits its optional CPU report, including on platforms without Linux procfs
- **THEN** runner status preserves the existing runner-use figures and says the CPU report is unavailable
