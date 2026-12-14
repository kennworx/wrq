## Context

The launcher owns ordinary supervised startup deadlines. `exec` keeps the child PID; `/proc` is only diagnostic because a target can exit before the next poll.

## Decisions

- Publish `handover.json` by rename before exec. The launcher matches format, start token, PID, active source, and an attributable target directory, and consumes each ID once. Each accepted ID starts a fresh watch. The legacy socket probe is for boot, not handovers.
- On supervised failure, let the launcher reselect against the committed ledger instead of performing a second, potentially unobserved exec. Preserve apply's distinct health watchdog and failure settlement.
- Keep the handshake capability in the binary's `version --check` response, not the manifest or client protocol. Missing capability means restart-only. Older predecessors cannot enforce this rule themselves.
