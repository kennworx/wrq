## Decisions

- Time is an input (`now_ms`), never read inside the functions, so every transition is a table test.
- `silent_after` counts from the runner's last answer; `down_after` and `lost_grace` count from
  the moment the host was marked silent. That moment is `last answer + silent_after`, not the
  tick that noticed it, so a late tick reaches the same state as a timely one.
- `lost_grace` applies to every running job. A TLA job's checkpoint stays on its host, so after
  `host lost` an explicit resume is pinned back there; "waits for its host" is the queued, pinned
  job, which `Pool::outlook` never offers another host.
- A silent host is not offered new jobs (`available` is false), the same as a down one.
- The ended state `HostLost` has no way out: wrq never re-runs a job by itself.
