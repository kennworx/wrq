## 1. Load freeze

- [x] Test freeze selection, disabling, sample spacing, and thaw hysteresis.
- [x] Reuse confirmed freeze transitions and thaw once a fresh avg10 reaches the resume threshold, without a headroom check (#1495).
- [x] Replay the idle tests and lent pools, and show the thaw threshold and current load in job and waiting views.
- [x] Exercise Forgejo task pause and unpause with Fake Docker, keeping one-job live.
- [x] Document the CI timeout difference and show the freeze reason in job views.
- [x] Model and test reclaim-created saturation, preserving the model CPU grant and CI freeze limit.
