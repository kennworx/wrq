## Decision

With `admit_by_load` on, the ledger picks a fit by declaration in either eligible pool before considering overbooking. Within each choice, prefer tests. Brakes, memory and other eligibility checks still apply.

For overbooking, the candidate's clean median is a lower bound when a profile peak before the ramp cap is available. While a member is ramping, count its remaining peak before the cap (a missing bucket uses its declaration). Compute the later-half median from the full profile. The two settling buckets start after the last above-median bucket before the cap, or at the first median bucket if none exceeds it during startup. A setup blip cannot settle the ramp before a larger compile phase. Keep pending-start reservations separate from sampled load. After confirmation and settling, a sampled peak lets the load gate decide again; the ramp still counts in headroom until it ends. A quiet ramp can end early only with complete quiet evidence for the remaining startup profile, not a lull followed by heavy buckets. A final partial bucket contributes only its time before the cap.

No config, ledger schema, runner or deployment changes.
