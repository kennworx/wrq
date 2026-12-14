## Why

Full version names make it difficult to scan the runner page, CLI and deploy output. See #1301.

## What Changes

- Show compact version labels; keep full names available on the page and from the CLI.
- Leave stored versions, update and deploy decisions, and API fields unchanged.

## Capabilities

### Modified Capabilities

- `runner-deployment`: Display a short runner version without changing its identity.
