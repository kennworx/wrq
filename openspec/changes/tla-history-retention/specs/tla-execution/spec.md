## ADDED Requirements

### Requirement: Bound the history of TLA runs

When a run settles, the coordinator SHALL drop the runs of its key beyond the newest `keep_runs`
of the host config, except the latest complete run of the key and the run with the longest running
time, which it SHALL always keep with their level series. When the stored entries and series of all
keys together then exceed `max_disk`, it SHALL drop the level series of the oldest runs, none of
the always-kept runs among them, and SHALL drop an entry only after no series is left to drop,
oldest first. A run whose series was dropped SHALL keep its entry, and its series SHALL read as
absent. The coordinator SHALL report the number of entries and series stored, the bytes they use
and the cap in `wrq status --json` on each TLA or Quint job's `progress.history` and in the host
config view.

#### Scenario: More runs than the limit

- **WHEN** a key holds five runs and `keep_runs` is 3
- **THEN** only the three newest remain, besides the always-kept runs

#### Scenario: The always-kept runs

- **WHEN** the oldest run of a key is its longest and an older complete run is its latest complete one
- **THEN** both remain after retention although they are beyond the newest `keep_runs`

#### Scenario: Over the disk cap

- **WHEN** the stored history exceeds `max_disk`
- **THEN** the series of the oldest runs go first and every entry stays while that is enough

#### Scenario: Disk use is shown

- **WHEN** a client asks `wrq status --json` while a TLA job exists, or reads the host config view
- **THEN** the reply names the bytes the history uses and the cap
