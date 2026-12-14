## Decisions

- Copy SQLite files and sidecars as a unit with writers fenced; convert only the coordinator copy and leave the input intact.
- Move waiting demands into the global queue, retaining model sizes and the Forgejo host pin. Transfer the remaining ledger to the original host.
- Bind relative archive references at pool startup; refuse startup with image fencing if imported queued jobs lack reservations.
- Publish a single durable completion marker for both trees. Service cutover remains an operator decision; keep intake fenced through recovery.
- Preserve the runner instance, mount paths and engine. Require Forgejo one-jobs to finish before restarting the service that owns their filtering sockets.
