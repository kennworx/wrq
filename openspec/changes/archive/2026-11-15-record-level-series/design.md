## Decisions
- The owner's later direction selects SQLite for level-series storage. Transactions preserve a
  readable series across interruption; an atomically published SQLite snapshot serves live reads.
- Levels discovered between progress lines form a range with one time and one aggregate size.
  Heartbeats retain current counters and resources. Rows include the checker's progress interval.
- Samples carry cgroup memory, checker RSS, and a bounded walk of metadir and recovery files.
  tlx's end-of-search accounted memory is captured when it is printed. The walk excludes wrq
  checkpoint metadata and marks incomplete readings.
- The runner copies the database with the retained checkpoint; the resumed supervisor records a
  resume and continues the previous running time and level baseline. The coordinator retains
  the latest observed samples across a failed recovery even when the older checkpoint is kept.
  Older adjacent records are merged at the cap; merged rows retain the number of resumes they cover.

## Verification
Parsing, database compaction, heartbeats, resource reads and recovery are covered by unit tests.
A real tlx Docker fixture checks progress, resource readings, pause/recovery and a killed attempt.
