## Decisions

Use Linux PSI `some`, not throttled time. Each contiguous host pressure segment divides stalled time by measured elapsed time and keeps both bounds. Missing readings leave gaps, not lost segments. Host pressure does not contribute to contention. Allocation samples associate each attempt with its known tests or lent pool; ambiguous moves leave a gap. Use the pool's 10-second load and the container pressure between counter readings. Union contended intervals, clip to the attempt, and divide by its elapsed time. Either signal alone suffices; without either the share is unknown.

Poll live host PSI on a procfs-only thread so a stalled Docker listing cannot delay it.

Pressure columns are nullable and live host readings are not persisted. Load-aware admission uses the settled contention share, not the raw readings.
