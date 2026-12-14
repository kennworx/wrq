## ADDED Requirements

### Requirement: Coordinator startup diagnostics

The coordinator SHALL record entry into its startup steps independently of stderr and log it on a best-effort basis in `startup.log` in the state directory with elapsed time since coordinator startup began. Steps include HTTP bind, claim, image retention scheduling, ledger open, migration, ledger vacuum, version-history import, ledger load, runner open, and reconciliation. When the live version switch readiness deadline expires, the failed marker and any rollback log SHALL name the last startup step reached. A blocked log sink SHALL NOT prevent writing the failed marker or executing the previous version.

#### Scenario: Startup stalls during reconciliation
- **WHEN** a switched-to coordinator stalls during `reconcile` until the readiness deadline expires
- **THEN** `startup.log`, when writable, identifies that step with its entry time, and the failed marker names it as the last step reached

#### Scenario: The log sink stops draining
- **WHEN** the service's stderr stops draining
- **THEN** the startup diagnostics do not consume stderr capacity, and the guard can still record the last step in the failed marker and execute the previous version
