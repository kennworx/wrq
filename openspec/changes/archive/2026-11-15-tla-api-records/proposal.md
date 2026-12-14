# Render TLA records after the #54 rebase

## Why

#54 introduces TLA submissions while the #65 HTTP views use container-only declarations. The
Coordinator directed the second branch to rebase and add TLA rendering and filter coverage, so
a TLA job cannot break the jobs list.

## What Changes

Use the job file's kind and TLA declaration plus stored TLA input to render kind, spec, size,
content cache id and configured CPU/memory demand. Accept kind filters in jobs and history.
Keep container behavior, cached result handling and the three review fixes intact.
