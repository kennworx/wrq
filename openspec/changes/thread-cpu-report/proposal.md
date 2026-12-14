## Why

The coordinator's process-wide CPU figure cannot tell which service threads use the CPU (#1645, #1658). The service threads already have names; runner status should report their CPU use without a profiler.

## What changes

- Append sampled Linux thread CPU and process CPU to `wrq status --runner`, through an optional field in the existing HTTP and exec version replies.
- Leave attribution on a representative fixture and any change to wake rate, concurrency or placement to later steps of #1658.

## Capabilities

### Modified Capabilities

- `client`: report process and per-name thread CPU without listing jobs.
