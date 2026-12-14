## Why

Page changes need a repeatable local preview and screenshots without a live queue.

## What Changes

Serve the coordinator HTTP API against disposable fixture data and build the page in a local container. Capture queue, job, hosts and history views with a containerized browser.

## Capabilities

### New Capabilities
- `web-preview`: Disposable page preview and screenshots.

### Modified Capabilities

## Impact

The coordinator gains a development-only fixture service; `just` exposes the preview and screenshot commands.
