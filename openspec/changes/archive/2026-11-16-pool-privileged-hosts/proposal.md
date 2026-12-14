# Privileged pool placement
## Why
Integrate #84's host permission with #61's chosen-host placement.
## What Changes
Keep service consent and require the selected host's `allow_privileged` flag.
## Capabilities
### Modified Capabilities
- `host-pool`: privileged job eligibility.
## Impact
Pool job data, eligibility, submission validation and tests.
