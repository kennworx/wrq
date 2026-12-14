## Decision

Keep a single startup maintenance thread as the attempt writer. Send terminal, cleaned attempts belonging to the running ledger to the coordinator as maintenance finds them, with at most one result queued. Disconnect the receiver before joining the thread on service exit. The coordinator applies those results through its existing settlement path. At the end of the pass, read the remaining attempts as before, including expired final facts and evidence of unreadable state. Invalidate cached counts for expired logs without reapplying outcomes, then lift the admission barrier.

## Trade-off

This removes the wait for work that follows a successful settlement; it does not release a reservation before the attempt's own cleanup, parallelize Docker reconciliation, or change the runner protocol.
