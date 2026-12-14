A nullable checkpoint attempt identifies checkpoint presence. Recovery CPU count is required when a checkpoint is present; fingerprint and byte count are independently nullable. Use the ledger's existing lossless unsigned encoding for fingerprint and bytes. The candidate still reads the computed `checkpoint_workers` from the earlier projection.

The schema-19 checksum commits with the typed columns only if the source payload is unchanged. Reset the bounded scan without clearing earlier readiness, and clear checkpoint facts on base invalidation. Serving lists do not read the new columns.
