## Why

#272 (cases C and D of #269). When only the runner restarts, the job containers keep running and the start must adopt them and go on: #154's reconcile already does, and nothing showed that a job ending on its own meanwhile ends with its true outcome. But the service answered nothing until the whole reconcile was done (20 s on the job host with 132 jobs): the page hung, and `wrq status`, `ls` and `cancel` ended exit 69 on the first fault, with no word that it was starting.

## What Changes

- The service reconciles on a thread (`Runner::maintain` and the attempt of each running job, as before, one path) and answers meanwhile. While it does, responses carry `recovering` (the number of running jobs being checked), `wrq status` and `ls` say so on stderr and list the ledger's jobs, the page shows a banner (`GET /api/status`), and nothing is admitted until the reconcile is done.
- Every client call retries a connection fault for `WRQ_RECONNECT_SECS` (default 120), not only `submit` and `wait`, and gives exit 69 only after that wait, with the wait named in the message.

## Capabilities

### Modified Capabilities

- `container-runner`: the start answers while it recovers.
- `client`: every call reconnects for the stated wait.
- `web-queue`: the page says recovering.

## Impact

`wrq-coordinator` (`serve_inner`, `respond`, `http`), `wrq-runner` (`Runner::open`), `wrq-cli` (`transport::call`, `status`/`ls`), the page, the glossary and the operator guide. Protocol: one optional response field, no version bump.
