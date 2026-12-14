# Quint jobs record like TLA jobs

## Why
A Quint job is a TLA job and must carry the same data. Its preparation (`quint verify
--emit-dir`) ran before the supervisor opened the level series, so a job that was still compiling
showed no rows, running time or estimate, and a resubmitted or listed Quint job was not handled
like a TLA job in two coordinator places (host pinning, the size its page shows).

## What Changes
- The page tests and the preview fixture show a Quint job equal to a TLA job, and a Docker test follows a never-ending Quint model through rows, pause with probe and resume.
- The supervisor records a heartbeat row every ten seconds while Quint prepares the model.
- A resubmitted Quint job is pinned to the host that holds its checkpoint, as a TLA job is.
- A Quint job's page reads its size, memory and cap from its host's ledger, as a TLA job's does.

## Capabilities
### Modified Capabilities
- `quint-execution`: records while preparing, host pinning and the page's size.

## Impact
`wrq-runner` supervisor, coordinator job view and submission, tests of both kinds side by side.
