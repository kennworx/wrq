## Design

The job's content id remains stable for cache lookup and public URLs. An explicit resubmission of a noncacheable outcome increments a durable attempt number before admission. Attempt zero keeps the legacy directory/id; later attempts use a distinct suffix. Coordinator restart, cancellation, observation, retention and log routes all use the current attempt id. Old attempts remain independently subject to runner retention.

Main's Job.size is canonical. When loading an older queued record without it, the coordinator reads the selected Sized demand from the ledger rather than guessing from the current declaration or CPU count.

The timer polls only the child and the clock. A separate output thread uses one 16 KiB buffer; final draining waits at most 100 ms. If the sink remains blocked, the supervisor records output_truncated and exits, terminating that thread with its process. The full engine log remains in the copied state directory. Final parsing reads a fixed file-length snapshot.

Violation parsing matches a supported diagnostic prefix and compares its property-name field exactly. Surrounding diagnostic words and source-module names cannot satisfy a must-fail expectation.
