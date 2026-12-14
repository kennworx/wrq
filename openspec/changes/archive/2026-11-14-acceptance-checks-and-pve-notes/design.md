The production ledger admits short local Docker container attempts in named groups
for acceptance checks 1 and 3. A release-file barrier keeps the attempts alive for
inspection and makes order assertions independent of Docker startup speed. The
fixture polls to completion and releases ledger resources after labelled cleanup.
TLA-sized requests exercise the ledger with container fixtures; they do not claim
to execute TLA models. Inspect all active services against their declarations and
admissions after every start.

Reuse the existing client outcome and interrupt tests for check 2, adding per-run
volumes, explicit stderr checks and Docker label queries. An interrupted run
returns after requesting cancellation, so a fresh wait observes settled cleanup.
The workspace gate already includes integration tests; no recipe changes are
needed. Docker absence is a test failure, not a skipped acceptance check.

The example pve host config makes #25's CPU layout and all default sizes explicit.
Its existing layout test reads that file. Operator notes distinguish preparation
from the manual Podman validation/deployment on #33 and document the currently
available status format and restart-based config application.
