## Why

A claimed start can be retried only after the runner proves it never accepted the attempt (#1247). The pool also needs the original placement inputs to restore a refused start.

## What Changes

- Treat missing attempt facts with a durable acceptance entry as uncertain.
- Retain the placement inputs of a selected pool admission so the ledger can restore them after a proven refusal.
- Leave automatic requeue, sender enforcement, and image removal disabled.

## Capabilities

- `container-runner`: distinguish an unknown outcome from a proven start refusal.
