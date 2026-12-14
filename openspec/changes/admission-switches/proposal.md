## Why

Issue #959 prepares the tests pool for admission by measured demand. The four independent host switches need safe defaults and validation before their later implementations.

## What Changes

- Parse the four switches, all off by default, and retain them in host snapshots.
- The original limit-mode requirement is superseded by the always-on hard-quota pool in #1548. No separate pool declaration is required.

## Capabilities

### Modified Capabilities

- `host-config`: reserved admission switches and their validation.

## Impact

Host config parsing, snapshots and reference documentation in `wrq-core`; the config HTTP contract carries the fields as optional for older servers. No admission behaviour changes.
