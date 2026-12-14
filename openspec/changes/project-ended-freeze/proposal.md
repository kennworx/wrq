## Why

The typed ended exec-list candidate knows whether an overload freeze was recorded but loses its timing and control revision (#1804, part of #1684).

## What Changes

- Add a typed ledger projection for the four overload-freeze facts, retaining optional presence and full unsigned widths.
- Reconstruct the record only in the typed candidate and keep the existing exec response path, wire contract and runner telemetry unchanged.

## Capabilities

### Modified Capabilities

- `ledger`: project the ended attempt's overload-freeze facts.

## Impact

The coordinator advances its SQLite ledger schema to 13; earlier list and Stats projections stay ready during bounded backfill.
