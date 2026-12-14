## ADDED Requirements

### Requirement: HTTP historical snapshot retirement

The pool coordinator SHALL maintain its isolated HTTP historical log snapshot cache independently
of entry and byte pressure. It SHALL retire entries whose last access is older than the configured
maximum age and entries whose job or attempt is no longer recorded. The maximum age SHALL default
to 604800 seconds, with `WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS` providing a positive integer override;
zero or an invalid value SHALL use the default. Retirement and pressure eviction SHALL NOT remove
a snapshot while a log-window reader holds it. Local cache retirement SHALL NOT itself mean that
the runner expired the log: subsequent requests SHALL retain the explicit expired, unavailable and
unreachable answers according to the runner's evidence.

#### Scenario: Retire an old or unreferenced snapshot
- **WHEN** maintenance finds an entry older than the configured age or without a recorded job or attempt
- **THEN** it retires that entry even when the cache is below its entry and byte limits
- **AND** a young entry whose job and attempt are recorded remains cached

#### Scenario: A reader holds a snapshot
- **WHEN** maintenance finds an eligible entry while a log-window reader holds its snapshot
- **THEN** the snapshot is not removed during the read
- **AND** a later maintenance pass can retire it after the reader finishes

#### Scenario: Request a locally retired snapshot
- **WHEN** a client requests a locally retired snapshot
- **THEN** the coordinator checks the owning runner and reports expired, unavailable or unreachable explicitly as appropriate
