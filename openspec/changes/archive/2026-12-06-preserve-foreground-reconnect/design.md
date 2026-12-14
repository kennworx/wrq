## Decisions

Persist the requested window with the lease identity, not with each renewal. Use the larger of the client's window (reconnect time plus the submit timeout, three call timeouts and two polls) and the configured coordinator grace. Refuse windows over one hour or submitted without a foreground lease. Older peers ignore or omit the optional field. Restart reconstructs live deadlines exactly as before, using the longer window when present.

A bare HTTP 404 is ambiguous during a restart. Retry it under the existing reconnect limit; structured coordinator refusals keep their exit codes. Record lease expiry independently of runner observations so a later observation cannot erase the cancellation note.
