## Why

[#1366](https://git.pve.local/sergey/wrq/issues/1366) needs a reviewable mgr-to-mgr wire contract before peer transport and archive transfer are selected.

## What Changes

- Define the draft in its own TypeSpec project and regenerate it with the existing API toolchain.
- Test each RPC and its reply over a fake byte transport.
- Specify ALPN compatibility, disclosure limits and the offer lifecycle without deploying a peer service.

## Capabilities

- New: `peer-contract`.

## Impact

Adds draft types, client and irpc protocol to wrq-api. Existing runner and client contracts, listeners, job placement and host config do not change.
