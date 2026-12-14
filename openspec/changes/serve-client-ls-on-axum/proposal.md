## Why

Move only `clientLs` to the opt-in private listener in #1821, without changing how clients list or page jobs.

## What Changes

- Mount the existing generated `clientLs` GET beside the other private client reads.
- Bound list reads and encoding separately from ordinary private reads.

## Impact

The legacy listener, exec listing, TypeSpec contract and routing stay unchanged.
