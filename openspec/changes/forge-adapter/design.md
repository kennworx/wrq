## Context

The coordinator polls and provisions CI jobs before ledger or pool admission. Local and pool starts share the same launch path, and cleanup precedes conclusion lookup.

## Decisions

- Keep the Forgejo poll thread and its config and credential checks. Pass its results through shared durable intake, with provisioning supplied by the adapter.
- Bind lifecycle operations at service wiring. The coordinator uses that binding for queued withdrawal, running stop requests, outcome lookup and local start. The pool runner binds the same production implementation without putting the binding on the wire.
- Leave one-job, the filtering socket, and runner cleanup unchanged. Keep conclusion lookup outside the coordinator loop after cleanup. Release the reservation without waiting for the conclusion.

## Verification

Keep the existing Forgejo checks. Use a fake adapter to exercise durable intake and show that shared lifecycle operations use the bound implementation.