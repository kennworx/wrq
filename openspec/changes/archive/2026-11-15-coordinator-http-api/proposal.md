# Coordinator JSON and log API

## Why

Implement #65, following #23, #27 and the prototype API. The coordinator needs a LAN HTTP
interface for the forthcoming page, separate from authenticated Docker-context CLI transport.

## What Changes

Expose jobs, details, hosts/ledger, filtered history and loaded config; cancel and queued priority
changes share coordinator operations. Serve log windows, server search, raw streams and SSE tails
with memory bounded independently of retained log length. No page or TLA controls in this change.
