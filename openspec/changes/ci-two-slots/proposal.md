## Why

Issue #163: every `just ci` run of every Worker goes through one slot, and Workers wait 10 to 60
minutes for a test run. The owner decided (2026-11-16) on two slots, confined to the P cores of the job host
because the job host is shared with agents that do not queue through wrq.

## What Changes

- `WRQ_CI_SLOTS` defaults to `2` (in `just/scripts/ci-run.sh`, the one place the default lives). It first shipped at `1`: with two gates at once on the job host, 3 of 4 concurrent gates failed, each on a different Docker-backed test. #179 found why (fixtures that shared a runner host and a content-hash job id across gates, a job limit too tight under load, a retention sweep that removed a referenced checkpoint) and fixed it; two gates at once then passed.
- CI containers (the image build and the recipe run) are confined to `WRQ_CI_CPUSET`
  (`--cpuset-cpus`, default `16-31`, the job host's `general` ids). `WRQ_CI_CPUS` stays the quota
  and the Cargo/nextest concurrency cap.

## Capabilities

### Modified Capabilities
- `ci-runs`: two concurrent runs by default, inside a CPU set.

## Impact

`just/scripts/ci-run.sh`, `docker.compose/ci.yml`, `just/README.md`, `GLOSSARY.md`, the operator guide,
a slot test with a fake Docker (`just/tests/ci-slots-test.sh`).

## Non-goals

The guard container (1 CPU) is not pinned. Per-slot CPU ids for the Docker acceptance tests are
added only if running the gate twice at once shows them flaky (#179 measured up to 8 sibling containers pinned to one CPU
but traced no failure to it).
