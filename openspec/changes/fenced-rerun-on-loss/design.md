## Decisions

- Count the initial fenced loss toward `placement_lease.max_losses` (default 3). A recorded preparation with no issued grant can requeue on host-loss grace or preparation expiry, since it was never authorized to launch. If a grant was issued, take-back waits for the last issued lease and grace. User cancellation does not requeue.
- Commit the original queue entry and the fresh attempt identity together with the old attempt's cleanup reservation. The last issued deadlines and settlement windows are unchanged.
- Send successors only to runners advertising the new optional capability in addition to the existing fence. Do not change eligibility for other non-initial attempts or fall back to a legacy start. Stage updated runners before updating the coordinator.
