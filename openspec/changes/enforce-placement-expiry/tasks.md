## 1. Enforce placement expiry independently

- [x] Run expiry enforcement outside the pool runner service and verify stop after removal.
- [x] Provide a separate service unit and document the staged rollout.
- [x] Exercise expired and renewed leases using fake Docker without the pool runner service.
