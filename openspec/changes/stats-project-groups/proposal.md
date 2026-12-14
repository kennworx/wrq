## Why

Issue #1119 requires Stats to compare projects; host-wide TLA and Quint rows hide which project the runs belong to, and raw Forgejo repository IDs are hard to recognize.

## What Changes

- Group model checks by project and kind and link to project-scoped model details.
- Show Forgejo CI under `<repository name> ci`, including older runs when the name is known from another retained job.

## Capabilities

### Modified Capabilities

- `web-queue`: Stats project grouping, filtering and details.

## Impact

Stats API overview rows always carry a project. Host totals and stored job sources are unchanged.
