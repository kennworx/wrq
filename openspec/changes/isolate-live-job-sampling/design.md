## Decisions

List running containers once. Read each job independently with a short deadline and publish completed reads without waiting for other jobs. A job with a timed-out read still in flight does not start a duplicate read. Collect a late result on a later pass if the same container is still listed; use the original sample timestamp. Keep the last reading on a timeout. If only some containers supply CPU rates, publish their sum with the oldest timestamp among those rates, mark the reading partial, and name a container whose rate is missing.

Carry the reason as an optional field through the runner observation and page record. Retain a recent reading with its failure note until the 40-second expiry. Preserve the last successful reading's age; older peers can omit or ignore the new field.
