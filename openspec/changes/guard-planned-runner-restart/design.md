## Decision

Use a manual queue hold because it is durable even when the launcher falls back to an older
reader. Take or verify it before the active-job snapshot; retain it on refusal, timeout and
success. The operator verifies the new build and configuration before releasing it.

Bind the probes to the labelled local Quadlet container through Docker exec, not the client's
context or HTTP URL. After the synchronous unit restart, require a different container, service
readiness and the original hold. This prevents dropping streams in a planned restart without
changing the filtering proxy or trying to preserve streams across crashes.
