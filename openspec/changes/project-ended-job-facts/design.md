## Decisions

- Keep the schema-9 indexes. Create schema-10 indexes on an empty key table; discover old jobs in bounded primary-key batches, with a durable cursor and an indexed queue for inserts and edits. Preserve actual end time, CLI cursor time and the separate Stats fallback.
- A non-NULL SHA-256 of the unchanged payload marks the parent and its child rows ready together. Verify the original bytes inside the writer transaction. Merge legacy attempt rows under that lock; changes to those rows invalidate the projection too.
- Preserve the progress a cancellation can retain during an image build. Clock, current host configuration and Forge visibility stay read-time inputs.
- Overflowing unsigned quantities use big-endian bytes rather than lossy SQLite reals; ordinary values stay integers.
