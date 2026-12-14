## Why

A missing move confirmation or unsettled direct lent start can leave a selected model waiting indefinitely without distinguishing routine reclaim from a host fault (#1440).

## What Changes

- Report a reclaim deadline for fresh admission and thaw, per selected host.
- Escalate missing confirmation without changing placement, releasing reserved IDs, or stopping borrowers.

## Capabilities

- `ledger`: Reports overdue reclaim work without weakening CPU exclusion.

## Impact

Coordinator waiting reasons and logs, the lend/reclaim model, and operator guidance. No config or wire changes.
