## Decision

Use the published queue view for an in-progress continuation cursor in the same attempt. Initial, changed-attempt and terminal reads keep the existing coordinator answer so full details and retained job lookup stay intact. Do not change the 250 ms replay wait in this step.

The runner still atomically replaces the attempt JSON. Key a bounded replay index by the opened file's version, not just the attempt ID. The first read of a changed file validates and decodes it outside the coordinator loop. Further reads seek by sequence and copy only the requested text fragment; they must reopen the file to notice replacement, expiry, or removal. Keep at most 32 file versions and only decode files up to 1 MiB into an index. Larger files keep a validated cursor bound for end-of-log reads and stream for earlier cursors. This avoids reading old bytes on the hot path; it does not turn JSON publication into an append-only log.
