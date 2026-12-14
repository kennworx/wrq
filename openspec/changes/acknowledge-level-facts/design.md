## Decisions

The report an observation publishes is the earlier attempts' rows followed by the
run's stored rows, merged from the oldest end to at most the store's cap (1000 rows)
with the same merge the store applies, plus the latest stored sequence.

The coordinator's Store knows the last sequence stored for an attempt, including
sequences whose rows were merged away. The coordinator sends it as `acknowledged` in
each request that observes an attempt; the runner drops the facts at or below it from
its reply. A missing `acknowledged` is zero, so a protocol 3 coordinator receives all
facts, and a protocol 3 runner ignores the field and replays them: Store append is
idempotent per attempt id and sequence.

An observation that brings no new fact keeps the series of the previous observation.

## Verification

Coordinator tests: a long run's report stays within the cap and names the latest
sequence; after a coordinator restart the request carries the stored sequence, the
reply holds only newer facts and a repeated report stores nothing twice.
