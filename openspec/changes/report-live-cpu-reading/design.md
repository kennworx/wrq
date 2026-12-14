## Decisions

Carry the sample time with the runner's saved usage. A poll that repeats the same reading must not advance the job meter or extend the live series. Failed samples do not change the last successful sample time. Report the cleanup phase at the read boundary without changing how the runner retries cleanup or how the ledger holds reservations.

The page uses the last series point for age; status uses the meter's timestamp. The 40-second display threshold does not change admission figures. Stale live status JSON omits `meter` and reports an age when known; the existing status API envelope is unchanged.
