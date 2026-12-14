## ADDED Requirements

### Requirement: Pool attribution on sampled resource use

The runner SHALL attach the known tests or lent pool to a container sample at sampling time. The metric store SHALL report CPU-hours, memory GiB-hours and throttled time by host and named pool over the requested window, independent of the jobs still in the ledger. Overlapping retained minute totals SHALL contribute CPU-hours and memory GiB-hours and mark throttled time incomplete.

#### Scenario: A lent CI job moves to the tests pool

- **WHEN** the sampler observes a job before and after a confirmed reclaim
- **THEN** its earlier samples SHALL contribute to the lent pool and its later samples SHALL contribute to the tests pool on that host

#### Scenario: No pool is recorded

- **WHEN** a sample lacks confirmed pool attribution or was recorded before pool attribution existed
- **THEN** it SHALL contribute to its host's totals but not to a named pool's totals

### Requirement: Show sampled pool figures in Stats

The Stats API and page SHALL report sampled CPU-hours, memory GiB-hours and throttled time by host and named pool for the selected window, with the first included sample timestamp or overlapping rollup minute start.

#### Scenario: Only older samples exist

- **WHEN** the window contains no attributed samples or rollups
- **THEN** the API SHALL return no pool rows and the page SHALL show no data, not zero usage

#### Scenario: A window spans the start of attribution

- **WHEN** the window includes both attributed and unattributed samples
- **THEN** the page SHALL show when each pool's included data starts and explain that samples without a pool are included only in host totals
