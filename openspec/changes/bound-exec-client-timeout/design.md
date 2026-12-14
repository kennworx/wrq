## Decision

Keep HTTP first and use the existing exec deadline. A deadline is terminal for exec, unlike a failed connection to a runner that may be starting. Retry a supported read against the configured HTTP address once because the address may have become reachable during the exec call. Do not send an exec mutation again after an ambiguous timeout. A foreground wait deadline leaves cancellation to the existing lease expiry; interrupts and other wait errors keep their existing handling. This change does not translate a live exec log cursor into an HTTP replay cursor. The client tracks the deadline through process exit and pipe closure, sends TERM to the local exec process group at expiry, and escalates to KILL after one second if needed. Neither Docker stderr nor its exit status can identify a deadline. At expiry the client collects available diagnostics without waiting for EOF from a descendant outside the local exec process group.

## Verification

Exercise the deadline with and without a configured address and compare HTTP and Unix socket reads while the coordinator loop is parked. The live `/bin/true` observation isolates an exec failure that does not involve the coordinator, but does not establish the cause inside Podman or that the switch caused it. The underlying incident stays open in #1340.
