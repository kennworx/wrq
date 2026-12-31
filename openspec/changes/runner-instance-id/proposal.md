## Why

Issue #211: runners started by `just/scripts/runner.sh` all use `--host job-host`, and a runner's sweep removed every
wrq-labelled container, network and volume whose `wrq.host` was its own host name and that was not its own
attempt. Two runners on one Docker host that share the host name therefore removed each other's job
resources (the likely cause of the `attempt container missing or start interrupted` gate failure on the job host).

## What Changes

- Every runner has an instance id: random, made at its first start and kept in its state directory
  (`runner-id`), so it survives a restart.
- The runner puts the id on every resource it creates as `wrq.runner=<id>` (`wrq.image.runner` on an image
  build, as for the other image labels), beside the existing labels.
- The startup sweep and the periodic maintenance list by that one label, check each returned object's
  labels themselves, and remove only an orphan among objects with this runner's id and host. Objects of
  another runner, and legacy objects without `wrq.runner`, are left alone; `just docker-clean` removes a
  legacy object when it is old.
- The ledger and status still work per host name.

## Capabilities

### Modified Capabilities
- `container-runner`: the instance id, and a sweep that is bounded by it.

## Impact

`crates/wrq-runner` (`instance.rs`, `docker.rs`, `retention.rs`, `runner.rs`), `GLOSSARY.md`,
`just/README.md`, the operator guide.

## Non-goals

Giving two runners on one Docker host the same host name on purpose (they should still have distinct host
names), and removing legacy objects (#184).
