## 1. Launcher backup

- [x] Test backup before candidate start, committed WAL data, unchanged schema, publication failure, retention, and give-up diagnostics.
- [x] Publish and rotate the pre-schema backup and record its disposition.
- [x] Keep the ledger path explicit at the coordinator startup boundary.
- [x] Document the operator recovery procedure for a shared-ledger candidate.
