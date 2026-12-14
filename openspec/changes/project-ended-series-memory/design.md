Reuse the existing detail row keyed by job, kind and position. Sample memory is a required unsigned byte count in the legacy sample, not a nullable measurement. Use the ledger's integer or big-endian blob encoding. SQL NULL marks unfilled memory or an untouched CPU history row; it is never interpreted as zero on a ready detail row.

Reset the bounded scan and set schema-15 readiness in the same transaction as the sample updates, guarded by the unchanged payload. The existing ready-key cleanup removes the detail rows on invalidation; the base checksum invalidation also clears the schema-15 marker. A missing attempt and an empty detail series keep their existing representations.

Read only the detail rows in position order for the internal candidate. The whole-Job oracle still reports keyed container readings as a difference and its allowlist stays empty.
