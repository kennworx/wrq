## Decision

The pool coordinator periodically checks cache entries against recorded job and attempt identities
and their last-access times. It removes old or unreferenced entries even when the cache is below
its entry and byte limits. The existing cache exclusion extends through the HTTP window read, so
maintenance and pressure eviction cannot remove a snapshot held by an active reader. A busy cache
makes maintenance skip that pass and try again on the next pass.

The coordinator reads `WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS` at startup; its default is 604800 seconds,
and zero or an invalid value uses that default. The age file already used for least-recently-used
eviction records last access. A later request still checks the owning runner, preserving the
existing expired, missing and unreachable answers rather than treating local retirement as runner
expiration.
