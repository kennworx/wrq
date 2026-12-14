## Decision

Evaluate the run repository, head repository ID/name and fork flag, event, original actor, rerun initiator, attempt number, and branch from the queued-run response. An absent accept list or missing metadata fails closed. Keep the full listing for diagnostics and use the same eligibility function to exclude refused jobs at the forge-neutral intake boundary. Fetch jobs only from the observed run attempt. Pagination may change the repository URL from its name to its ID, but must stay on the same attempt. Evaluate cached and fresh poll metadata alike; do not cache an eligibility verdict. Launch and live views are deferred to step 4.

`wrq github check` can read a named pool host's config and accept list without startup or mgr key initialization. Existing operator-owned Actions settings are not changed.
