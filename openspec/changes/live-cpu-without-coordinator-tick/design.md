## Decisions

Use the already-kept sampler result as a read-only overlay over the last queue snapshot for local running attempts. Match the attempt ID, host and start time; a sampler reading is not evidence of a lifecycle transition. Preserve measurement timestamps and partial-reading reasons. Do not change durable meters or admission. HTTP status retains its normal response when the coordinator answers promptly and uses the existing scoped snapshot after a short wait. Remote observations and the legacy exec transport are unchanged.
