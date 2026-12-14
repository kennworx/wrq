## Why

An image deletion can outlive its client. Coordinators sharing an engine need one durable intake fence before apply can be enabled (#1156).

## What Changes

- Persist engine-local fences and epoch-scoped opaque-intake reservations.
- Defer opaque intake while fenced and allow explicit operator clearance.
- Apply retention on a single host or selected pool runner in bounded, fenced batches. Enable fenced opaque intake in configured pools and allow operator clearance of ambiguous intake (#1229).

## Capabilities

### Modified Capabilities

- `container-runner`: Engine-local intake fencing and guarded retention apply.

## Impact

Coordinator and runner intake, the image CLI, and engine-local deployment.
