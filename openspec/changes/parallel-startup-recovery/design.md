## Context

Startup already runs maintenance away from the coordinator loop and can publish cleaned settlements before retention finishes. The ledger remains owned by the coordinator loop.

## Decisions

- Check saved ledger attempts in bounded groups and use a Docker listing scoped to each attempt, rather than repeating an inventory of the whole runner for every attempt. Non-ledger maintenance remains serial.
- Consume each group's results in the original traversal order. Keep the existing early settlement and the conservative unreadable-attempt and missing-state handling. Join every check before sweeping or releasing the service lock.
- Count completed checks independently of ordered settlement, including faults. Expose the counter alongside the existing total, without changing that field or adding another readiness protocol.
