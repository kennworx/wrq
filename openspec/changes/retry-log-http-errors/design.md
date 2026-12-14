## Decision

Retry each log stream's HTTP 4xx or 5xx response once after a short interval. A persistent failure records the status and container id in the attempt's diagnostics, exposed in the job note, without advancing that stream's cursor. The other stream remains independently readable. Subsequent polls retry again; the container's state, not the log response, determines its outcome. A missing main container without a known exit remains an error. Other log faults, including malformed frames, retain their existing error outcome.

This does not infer whether a Forgejo task is complete from the log endpoint; the available records did not establish a reliable task-completion signal.
