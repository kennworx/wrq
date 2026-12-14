## Why

Issue #234 (a follow-up of #211): a sweep or cleanup must never remove an object that does not carry its
own owner's label. The owner treats the removal of a ruex object, or any other tenant's, on the shared
Docker host as an incident. #211 bounded the sweep; the audit on the issue found the job cleanup listing by
`wrq.host` and `wrq.job` alone (no runner id), the container lookups of a running job doing the same, and
several scripts removing by a listing filter or a name without looking at the object's own labels.

## What Changes

- A runner's job cleanup and its lookups of a job's containers (stop, pause, copy, inspect) select by
  `wrq.runner=<own id>` as well, and use an object only after its inspected labels show this runner's id,
  host and job. A persistent volume is still never removed.
- `just/scripts/ci-clean.sh` and the cleanup of `just/scripts/ci-run.sh`, `just/scripts/dev.sh`, `just/scripts/runner.sh` (`down` and the
  image-build cleanup) and the image scripts remove an object only after its inspected labels carry the
  owner's marker (`wrq.ci.run`, `wrq.dev.run`, `wrq.runner`, the build marker), never by a name or a
  listing filter alone.
- Test fixtures that remove Docker objects check the object's labels first.
- A script-level test keeps every removal in `just/` and `docker/` on the list of those that check an owner
  label.

## Capabilities

### Modified Capabilities
- `container-runner`: a runner removes only objects with its own id, in cleanup as well as in the sweep.

## Impact

`crates/wrq-runner` (`docker.rs`, `lifecycle.rs`, `retention.rs`, `runner.rs`), `just/scripts/*.sh`, the Docker
fakes of the script tests, `crates/wrq-cli/tests`, `just/README.md`.

## Non-goals

Removing legacy objects that carry no runner id: an attempt started before #211 leaves its objects to
`just docker-clean` (#184).
