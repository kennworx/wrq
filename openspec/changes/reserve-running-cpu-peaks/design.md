## Decision

Use the existing Burst reservation as a floor for every running tests-pool member. For settled lent-pool members that were not overbooked, use its historical part (90th percentile of clean attempts' p90 CPU) instead. The declaration is the fallback without sufficient clean history. Measured use can still exceed the history floor and the declaration. Keep pending borrower reservations additive so they cannot be hidden by the load reading or forecast.

No changes to thresholds, settling, configuration, or freeze. Synthetic regressions and a reconstruction using the owner's December 5 incident figures demonstrate the admission gap; exact decision-time inputs remain unconfirmed.
