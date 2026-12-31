## Why

Issue #300 (production fault on the job host, 2026-11-18): `wrq ls` printed only `wrq: ` and a gate client lost the
coordinator after 45 minutes, while the last log line of the runner was
`docker stats --no-stream ...: timeout waiting for stats` for a container removed after the listing. One
`docker stats` call covered all of an attempt's containers, was bounded only by `timeout 600`, and the
periodic maintenance that polls every attempt ran on the thread that answers requests. A client whose
`timeout 10 docker exec` ended silently printed an empty message.

## What Changes

- Each running container gets its own `docker stats` call, bounded by 5 s, all at the same time. A call that
  fails or times out is no sample for that container and nothing else; observation never fails on it.
  This replaces the requirement that inspected the containers after a stats failure.
- The combined service runs its periodic maintenance on its own thread, so a request never waits for Docker.
- A client call that Docker or `timeout` ended without a message reports why (`the coordinator did not answer
  within 10 s`, or the exit status), never an empty `wrq: `.

## Capabilities

### Modified Capabilities
- `container-runner`: a stats failure or timeout is no sample for that container only.

## Impact

`crates/wrq-runner/src/{stats,lifecycle,docker}.rs`, `crates/wrq-coordinator/src/service.rs`,
`crates/wrq-cli/src/transport.rs`.
