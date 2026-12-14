## Why

A saturated persistent replay connection can lose its response on the legacy HTTP listener (#1735). Move only replay first (#1745, part of #1743), without changing the client origin or the replay contract.

## What changes

- Serve the generated replay mount on an opt-in private HTTP/1.1 listener, alongside the legacy listener and the same coordinator tick.
- Share the existing replay cap, park on publication futures, and confine a stalled pipeline to its own connection.

## Capabilities

- Modified: `client`

## Impact

Combined and pool coordinators, fixtures and the Manager's reverse proxy. No new public port, contract or state format.
