## Why

A replay cursor belongs to one attempt. A resumed job can otherwise hide its new output behind the old cursor, and the reader cannot tell which attempt is being followed (#831).

## What changes

- Bind replay requests to the last observed attempt and announce the current attempt on the notice channel for jobs with multiple attempts.
- Announce transitions and replay the new attempt from its beginning. Older coordinators and single-attempt jobs retain their existing output.

## Capabilities

### Modified Capabilities

- `client`: attempt-aware replay notices and cursor handling.

## Impact

The CLI follower uses the additive replay fields; job output streams remain unchanged.
