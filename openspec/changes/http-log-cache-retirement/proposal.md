## Why

The isolated HTTP historical log snapshot cache is bounded by entries and bytes, but old or
unreferenced snapshots otherwise remain until cache pressure evicts them (#950).

## What Changes

- Periodically retire entries older than the configured last-access age and entries whose job or
  attempt is no longer recorded, independently of cache pressure.
- Coordinate retirement with active log-window readers and preserve the existing explicit
  expired and unavailable answers.
- Default the coordinator's age limit to seven days and permit an environment override in seconds.

## Capabilities

### Modified Capabilities

- `coordinator-api`: retention of isolated HTTP historical log snapshots.

## Impact

The pool coordinator removes only its isolated cached copies; the owning runner's log retention
and job outcomes are unchanged. Operators can set the age through a persistent Quadlet drop-in.
