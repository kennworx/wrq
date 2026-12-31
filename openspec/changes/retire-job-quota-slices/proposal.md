## Why

On the job host (#1704), the engine removed one ended attempt's objects in about one second. Its quota slice still held `conmon` processes from removed Podman containers. Ten refusals repeated Docker inventory and kept the grant occupied for over six minutes (#1708).

## What Changes

- Publish ordinary attempt cleanup once Docker cleanup succeeds. Retire the quota slice independently; restart recovers that obligation from its marker.
- On the host, signal only verified conmon processes whose containers no longer exist. Report the processes blocking slice removal.
- Keep the placement-lease settlement path and wire fields unchanged.

## Capabilities

### Modified Capabilities

- `container-runner`: independent quota slice retirement after Docker cleanup.

## Impact

Runner cleanup, attempt retention and the Podman account's host quota helper. The updated helper must be installed on each quota-enabled host.
