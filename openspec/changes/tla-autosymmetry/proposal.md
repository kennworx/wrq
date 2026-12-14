## Why
tlx's automatic symmetry can spend CPU canonicalizing successors without merging any reachable states. A TLA job needs a way to disable it for just those configurations (#1582).

## What changes
- Add a TLA job and configuration option `autosymmetry`, on by default, without changing the content id.
- Refuse disabling automatic symmetry for Java TLC.
- Pass the effective setting to the supervisor and show an opt-out on the job page.

## Capabilities
### Modified Capabilities
- `job-file`: Read and validate the TLA option.
- `tla-execution`: Honor the setting at checker start and report it on the job page.

## Impact
TLA declarations, supervisor request, job-detail API and page. Do not use the key in project job files until the runner recognizes it.
