## Context

HTTP and exec requests meet at the coordinator; the caller supplies its worktree. This is not an authentication boundary.

## Goals / Non-Goals

Scope the four job controls consistently, including referenced model jobs. Do not introduce credentials or change reads or queue controls.

## Decisions

Check the stored source and references in the shared coordinator handler. An absent worktree denotes the owner/Manager class until a credential is chosen.

## Risks / Trade-offs

A caller can omit or forge the worktree. A later credential must enforce the identity at the API boundary.
