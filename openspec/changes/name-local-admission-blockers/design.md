## Decisions

- Reap finished attempt calls before deciding whether maintenance can take the idle slot. If the first due pass is busy, consider admissions once, then drain without starts or polls. Each job can still make one cancel, pause or freeze call while busy; retries wait until maintenance releases the slot. Once the calls drain, reserve the idle slot for maintenance. Starts and maintenance remain mutually exclusive.
- Publish the last pass's service obstacles as volatile diagnostics. Use the service reason in place of the ledger's generic admission reason, not in place of a resource, policy or queue-order blocker. Keep Hosts capacity figures available independently.
- Do not bypass active maintenance, skip a required image check, or impose a timeout on a shared image build. Diagnose these waits without guessing their completion times. A by-declaration fit does not acquire a new settling or start-confirmation rule.
