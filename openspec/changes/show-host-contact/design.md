## Decisions

- The state is the assigned host's **current** state, even for an ended job; it does not describe
  the host at the time the job ended.
- A restarted host is reported by the job outcome `error: interrupted by a host restart`. Host contact state is
  separately `up`, `silent` or `down`.
- An unassigned job has no host state. A single-host coordinator reports its assigned host as up.
