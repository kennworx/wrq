## Design

The launcher measures elapsed time with its monotonic clock. Atomic snapshots in the state volume survive unit restarts. Good versions are protected by version build retention. At the threshold the launcher examines enrolled predecessors using the existing layout, protocol, and committed-schema checks. It does not restore the ledger or change the apply, handover, or watchdog guards. The service reads the launcher's notice independently of ledger reconciliation.
