## Why

The coordinator's runner verbs need a shared contract before a persistent transport can be selected (#1353).

## What Changes

- Describe the current runner operations and exec envelopes in TypeSpec.
- Generate a client and an irpc protocol sharing the same `Api`, and exercise the client over the existing exec transport.
- Leave production dispatch, the exec wire and network listeners unchanged.

## Capabilities

### New Capabilities

- `runner-contract`: transport-neutral runner operations with exec compatibility.

## Impact

`wrq-api`, the coordinator's exec transport, and Fake Docker parity tests. A network endpoint and a large archive route belong to #1354.
