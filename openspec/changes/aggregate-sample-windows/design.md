## Design

The metric store aggregates raw samples and overlapping whole-minute rollups in SQLite, grouped by host, using time indexes. Each included sample represents five seconds for CPU-hours and memory GiB-hours. The query does not enumerate jobs from the ledger; allocation observations and presentation follow separately.
