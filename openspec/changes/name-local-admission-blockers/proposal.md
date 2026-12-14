## Why

A local job that fits both CPU and memory can be left waiting with only pool load figures. A due maintenance pass currently closes admission even when an outstanding attempt call prevents the pass from starting.

## What Changes

- Let fitting jobs through while due maintenance cannot start, without scheduling more ordinary polls ahead of maintenance.
- Report the service's admission blocker alongside the ledger's diagnostics in the queue, job detail and Hosts view.

## Impact

- Affected specs: coordinator-api
- Affected code: combined service, host and job views
- Load rules, load freeze and maintenance exclusion do not change.
