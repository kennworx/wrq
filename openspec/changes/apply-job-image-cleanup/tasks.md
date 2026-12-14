## 1. Guarded apply

- [x] Require both flags, a held and drained queue, and acknowledgement of engine quiescence.
- [x] Fence the runner and re-inspect before issuing bounded, reserved removal batches.
- [x] Report progress, changed tags and acknowledged totals; document operator preconditions.
- [x] Exercise preview, apply, locking and unsuccessful batches with Fake Docker.
