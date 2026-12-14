## Decision

Persist the coordinator's grant time separately from the runner's receipt. Keep the time across reclaim and CI job identity changes. Keep the observed origin for profile indexing and profile-derived ramp duration, falling back to the grant if no prior origin is available. Older ledger entries still use their existing origins. Expire declared startup charges at the grant deadline, but keep receipts for pool-window coverage and overbooking settlement.
