## Why

On the job host, running Quint jobs showed no states, rate, estimate or level rows
([#282](https://github.com/martynovs/wrq/issues/282)). An engine job runs `wrq exec` from the
`wrq` binary baked into its engine image, and `wrq-quint:9` was built before the fact spool
existed, so it never wrote `state/series.facts.jsonl`. The runner image had the current code, but
the job containers did not run it. The Docker tests hid this: they copied the freshly built `wrq`
into the job tree themselves.

## What Changes

- `RunnerConfig` names a supervisor binary. Before a TLA or Quint job starts, the runner copies
  that binary over the image's `/usr/local/bin/wrq`, so every job runs the runner's supervisor.
- `wrq runner` and `wrq serve` name their own executable on Linux. Elsewhere the image keeps its
  own binary, since a non-Linux binary cannot run in the container.
- The Docker tests give the runner the freshly built `wrq` through the same setting.

## Capabilities

### Modified Capabilities

- `tla-execution`: the job runs the runner's own supervisor.

## Impact

`wrq-runner` (`RunnerConfig`, TLA installation), `wrq-cli` (runner configuration), the Docker
tests' supervisor helper, `docker.compose/TLA.md`.
