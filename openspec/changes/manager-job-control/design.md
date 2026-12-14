## Decisions

Use the existing HTTPS and exec transports. The CLI reads an operator-provisioned file from an explicit path or the path environment variable. The coordinator compares fixed-size digests of the presented and configured values in constant time. Neither path nor value enters job input, job environment or mounts. Host-level access (including access to the daemon) remains trusted and outside this boundary.

Use a distinct bulk request so an older coordinator cannot interpret it as cancel-latest. Commit the Manager note before emitting the audit record.
