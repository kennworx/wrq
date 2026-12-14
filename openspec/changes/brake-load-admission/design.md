## Decisions

- Update a transient ledger latch from the coordinator's live tests pool load. The switch and its thresholds are in the host config; host pool files may not enable it.
- Hold tests-pool admissions when engaged; keep the declared cap for other admissions. A blocked tests-pool placement may still use an eligible alternative. No running job is stopped, resized, or frozen by the brake.
- Identify jobs that could otherwise fit, report why they wait, and count a held admission once per job per engagement. Sample the cumulative counters with host allocations for the selected Stats window.
