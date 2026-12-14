## Why

A coordinator must distinguish a proven refusal of a prepared start from uncertainty after losing a reply (#1247).

## What Changes

Add receiver operations for claimed starts, exact-token discard, and Ready claim reconciliation. Leave coordinator admission and image removal unchanged.

## Capabilities

- `container-runner`: receive claim-aware starts and reconcile unused readiness.
