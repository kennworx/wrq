## Why

An ordinary startup refusal can leave the service unavailable across unit restarts. A previously healthy binary is a safer fallback than an arbitrary older build (#1060).

## What Changes

- Persist rapid startup failures and the last two known-good volume versions per host.
- Fall back only to an older, eligible version that can read the committed ledger; report the result in launcher logs and HTTP status/config.

## Capabilities

### New Capabilities
- `launcher-crash-loop-fallback`: Bounded retry and safe fallback for repeated early exits.

## Impact

Runner launcher, version retention, status page, `/api/config`, and operator guide.
