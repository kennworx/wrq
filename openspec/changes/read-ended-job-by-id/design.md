## Decisions

The coordinator uses its current record for live jobs and for changes not yet saved. Otherwise it retrieves the full ended record by primary key. The same read transaction retrieves any earlier attempts still in the legacy attempt table, preferring attempts already embedded in the record. Typed summary columns and backfill state do not affect keyed reads.

Detail and replay still receive the surrounding queue snapshot for their existing rendering; log and wait lookups that only need the job request just the keyed record. Wrong-method requests check keyed existence before replying: 405 for an existing job, 404 for a missing id. Valid mutations still use the current state.

Pool retention candidate selection still uses the current state until the separate startup and saves change. Each sweep tries at most 32 keyed dispatches, less any outstanding retention refreshes. Replies also recheck the keyed record before refreshing the cache. The next sweep resumes after the last attempted id (including lookup failures), so bad rows do not stop the loop or block later jobs.
