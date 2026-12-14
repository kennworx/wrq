## Why

In #1489 a runner interruption left the HTTP route returning a bare 404. `wrq run` treated it as a coordinator refusal and tried to cancel its queued job. The service's lease grace could also be shorter than the client's reconnect window.

## What Changes

- Retry a bare 404 on HTTP follow and lease calls without discarding coordinator refusals.
- Remember a foreground client's requested minimum lease window and show why an expired lease cancelled a job.

## Capabilities

- Modified: `client` (reconnection and foreground ownership).
