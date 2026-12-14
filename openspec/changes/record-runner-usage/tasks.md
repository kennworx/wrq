## 1. Process and thread CPU

- [x] Verify minute reconciliation, exit accounting and retention with failing tests first.
- [x] Reuse the live thread meter to write typed process and thread-group rows and retain hourly rollups.
- [x] Check sampling against a held snapshot publication lock and measure CPU and storage on fixtures.

## 2. Route and display figures

- [x] Store the existing route counter's deltas per active template and status class, with hourly rollups.
- [x] Show the last hour and day in Stats and the latest complete minute with age in `wrq status --runner`.
- [x] Check additive wire compatibility and measure the three minute tables and sampler on fixtures.
