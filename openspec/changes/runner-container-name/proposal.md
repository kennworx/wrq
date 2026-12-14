## Why

The client hard-codes the runner container name `wrq-runner`, so a second runner on one Docker host (an acceptance or test runner) cannot be reached without a shim. The acceptance run of #104 found it.

## What Changes

- The client reaches the runner in the container named by `WRQ_RUNNER_CONTAINER`, default `wrq-runner`.
- A pool host entry already names its container (`container`, default `wrq-runner`) and the coordinator uses it; a test now pins that.
- `just runner-up`, `runner-down` and `runner-image` take the same variable for the container they create.

## Capabilities

### Modified Capabilities

- `client`: The runner container of the exec transport is configurable.

## Impact

`wrq-cli` transport, `just/scripts/runner.sh` and the operator documentation. No wire change: the `wrq vm` verbs carry the protocol version as before.
