## Decisions

- Read the handling thread's CPU clock before dispatch and after response preparation. Measure wall time separately over handling, before writing the response. Streaming rows count setup time; add streamed bytes when the response closes.
- Only static route templates and response status classes key the counts. Unrecognized paths share one template. Preallocate atomic counters and logarithmic microsecond histogram buckets for each row. Reports read atomics without blocking requests; figures can reflect different instants.
- Reuse the HTTP and exec version replies that already supply runner status. Omit the new field if no HTTP costs have been recorded; no protocol bump.
