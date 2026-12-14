## 1. Overload freeze

- [x] Add validated host thresholds and test freeze order, CI exclusion and hysteresis.
- [x] Reconcile runner controls one job at a time and prevent tests-pool admission while frozen.
- [x] Preserve timeout and cancellation, record frozen duration and freezes, and report recent unfreezes.
