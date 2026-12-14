## Why

The C2c audit in #1759 found that sampled image use cannot account for earlier versions, interrupted operations, or consumers without exact receipts. The storage step of #1809 records uncertainty before later steps wire those consumers.

## What Changes

- Add a combined-runner journal for unresolved image use and a bounded cutoff for settled unknown use.
- Advance the cutoff at each combined startup; do not modify split runners, execution, or deletion.

## Capabilities

### Modified Capabilities

- `image-retention`: durable unknown image-use coverage storage.

## Impact

The combined runner creates one SQLite file beside `attempts/`, outside the startup attempt scan. No API, host configuration, or image sweep changes.
