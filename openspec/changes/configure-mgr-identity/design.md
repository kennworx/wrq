## Design

Use the iroh key types without the transport. Resolve the configured identity file relative to the pool file. Store its seed as 32 raw bytes in a mode-0600 regular file; publish a complete key without replacing a concurrent creation. Open an existing file without following a final symlink. Derive the public endpoint ID locally.

Use the existing `PoolAccept` for each peer. Compare the parsed endpoint IDs for duplicates, not their textual encodings. Keep the peer allowlist and private key outside the queue state and its exported views. No network behavior changes.
