## Why

Issue #142 exposes the coordinator's host contact information to people inspecting jobs.
The job record already carries contact and grace, but the client did not show them or the
assigned host's current state.

## What Changes

- Status and ls job records carry the assigned host's current state.
- Text and JSON show that state and a lost-contact job's remaining grace.

## Capabilities

### Modified Capabilities

- `client`: show host state and lost contact in status and ls.
- `host-pool`: supply current host state on status and ls job records.

## Impact

Coordinator status and ls replies and the CLI's text and JSON output. The HTTP coordinator API
is unchanged. The two-runner Docker acceptance test is a later step of #142.
