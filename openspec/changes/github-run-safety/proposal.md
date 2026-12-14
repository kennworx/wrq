## Why

GitHub Actions can queue runs the host must not execute. Pin the accept-list decision before adding runner launch (#1595, part of #1568).

## What Changes

- Evaluate the existing pool host accept list against polled GitHub run metadata, refusing anything but an explicitly accepted same-repository push.
- Show the reason in the structured discovery result and `wrq github check`.
- Lint workflows in both forge directories for unsafe triggers on `wrq-ci`.

## Capabilities

### New Capabilities

- `github-run-safety`: fail-closed GitHub launch eligibility and workflow trigger policy.

### Modified Capabilities

None.

## Impact

Only read-only discovery and tests change. No new host key, background poll, credential or runner launch.
