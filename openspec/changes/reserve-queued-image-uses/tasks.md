## 1. Combined queue-use reservation

- [x] Resolve queued build and service references off admission.
- [x] Serialize intake with per-ID reservation registration; keep unsettled markers on failure.
- [x] Test both race orderings, unknown references, settlement, and unchanged legacy eligibility.
