## Why

Issue #433: a `docker stats` child that ignored TERM froze the runner's observe loop for 26 minutes.
Every poll waited on the one `timeout 5 docker stats` of its round, and `timeout` without `-k` waits
for a child that ignores TERM for ever. No exit was noticed, no job ended and no queued job was
admitted, although the cores were free.

## What Changes

- The runner kills every Docker child of `docker.rs` with KILL at the child's deadline, itself, and
  waits for it, so none is left `<defunct>`. A missed deadline is an error of that call, never a wait.
  Reads of Docker (`inspect`, `ps`, `info`, listings) have a 30-second deadline.
- The usage of the containers is sampled on a thread of its own, once a second; a poll reads the last
  lines the sample kept and asks Docker for no `docker stats`.
- The calls that keep `timeout` (compose, the log connection `docker system dial-stdio`, `df`,
  `sysctl`) get `-k 10`, so a child that ignores TERM is killed 10 seconds after the 600-second
  deadline. The log connection is on every poll's path.
- The sampler lists the running containers of the runner with one `container ls` (no `--all`, no
  inspection), once a second, even with no job.

## Capabilities

### Modified Capabilities
- `container-runner`: observation never waits on a Docker call that does not return.

## Impact

`wrq-runner` (`bounded.rs`, `docker.rs`, `stats.rs`, `round.rs`, `lifecycle.rs`), the coordinator's
service loop (`service.rs`), the fake Docker (`hang_stats`) and the GLOSSARY entry **Poll round**.

## Non-goals

Moving those calls from `timeout -k` to the runner's own kill.
