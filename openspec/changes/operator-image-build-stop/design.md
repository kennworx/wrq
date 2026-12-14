## Design

Use the same explicit Docker context and coordinator container for discovery and stop, regardless of the configured HTTP URL. Both requests select one runner. Stop is not replayed after a lost reply.

Only the isolated canary runner configures a build-helper socket in its environment. The merged engine-side proof requires a helper acknowledgment and a terminal engine rejection for the selected generation. A successful kill report distinguishes proof from confirmed slice removal. An unknown engine result keeps the slice for operator recovery.
