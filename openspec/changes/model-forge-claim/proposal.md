## Why

Before adding multi-site forge adapters (#1379), separate the forge's exclusive claim from a site's local queue and show what an actor pre-check can guarantee.

## What Changes

- Add bounded Quint checks of claims, actor policy, handle memory, and partition recovery.
- Add a TLC check of eventual claim and loser cleanup under explicit progress assumptions.
- Record follow-up gaps without changing the Forgejo adapter.

## Capabilities

### Modified Capabilities

- `wrq-models`: Check competing forge claims before changing the adapters.

## Impact

Model suite and model job declarations only; no runtime or configuration behavior changes.
