# Read TLA jobs and identify their content

## Why

Issue #54 adds TLA declarations, deterministic packaging, content identity and submission-time
cache decisions. The supervisor and engine image belong to #55. Container submissions retain
their existing behavior.

## What Changes

TLA jobs name a model directory (relative to the job file), spec, configurations and EXTENDS
directories (relative to the model directory). Configuration headers carry tlcq's `must fail`
expectation. Size, engine, timeout and deterministic TLC options can be declared.

The coordinator advertises host policy, packaging limits and configured engine identities.
Clients compute ids before submitting; the coordinator verifies contents and identity independently.
TLA submissions remain queued until execution is implemented.
