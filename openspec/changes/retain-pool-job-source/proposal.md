## Why

Issue #1360 makes a job's recorded source available at the pool boundary so a host can restrict which jobs it runs.

## What Changes

- Keep source in placement inputs for direct submissions, forge CI intake and model resumes.
- Refresh retained forge source as the coordinator resolves metadata.
- Add an optional accept table on each pool host entry, with a refusal reason in status.
- Leave existing behaviour unchanged when the accept table is absent. Do not activate the policy in the deployed configuration before fallback builds understand it.
