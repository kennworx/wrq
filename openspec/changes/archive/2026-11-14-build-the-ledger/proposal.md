## Why

wrq's queue needs the rules that decide which waiting job may start on a host: which CPUs it is
pinned to, whether its memory fits, and who goes first. They are decided in tickets 13, 14 and 25;
this change builds them as pure code, so the rules are tested before any container is involved.

## What Changes

- A host config, read from TOML: the TLA-affined and general CPU ids (every id left out is the
  reserve), the host's memory and its reserve, and the sizes (CPUs, memory, time cap, `may_borrow`).
- A ledger over a state value: submit, admit, finish, withdraw and reload.
- Admission rules: priority then first in first out, skip-ahead, home CPUs and lending, the memory
  fit, and every job pinned to concrete CPU ids, contiguous where possible.
- New dependencies of `wrq-core`: `serde`, `toml`, `thiserror`.

## Capabilities

### New Capabilities

- `host-config`: the file that lists a host's CPU ids, memory and TLA sizes, and how it is read and refused.
- `ledger`: the queue of one host and the rules that admit its jobs.

### Modified Capabilities

None.

## Impact

`wrq-core` only. No Docker, no I/O: the ledger takes a parsed config and returns decisions. The
runner and the CLI use it in later tasks.
