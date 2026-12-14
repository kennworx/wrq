## Decisions

- The floor is a host-config value, not a runner flag, because the ledger (which holds the config)
  is what decides admission. The runner only measures.
- The measurement is `df -Pk` of the attempt directory, plus the Docker root when `docker info`
  names a path the runner can see. One device is reported once, by its `df` name.
- The ledger keeps the last measurement in memory only. After a coordinator restart it admits
  freely until the first `runner-info` reply, about five seconds. A runner that reports nothing
  (older, or `df` failing) leaves its host unguarded rather than blocked: an unmeasured disk is not
  evidence of a full one.
- The guard sits in `Ledger::admit_matching`, so the single-host service and every pool host share
  it, and `waiting_reason` explains the wait.
