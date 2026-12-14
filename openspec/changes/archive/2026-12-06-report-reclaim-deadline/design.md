## Decision

Count 60 seconds using a monotonic clock from the first service pass that selects reclaim on a host for a model ready to start or thaw except for lent IDs. Start before inspecting borrower start readiness or requesting a move. Keep the clock across retries, not across a change of selected model, loss of selection, or restart.

With settled borrowers on an answering host, try the moves in the selection pass and grant on confirmation if placement still permits it. The pool collects the response in a later pass. The deadline bounds when an unresolved reclaim is escalated on a servicing coordinator, not when CPUs become free. Local moves run synchronously, so reporting can wait for a move batch to return. A diagnostic timer does not justify weakening launch reservations, allowing overlap or bypassing the load brake. Keep the current retries and let the existing runner confirmation or verified cleanup resolve uncertainty.
